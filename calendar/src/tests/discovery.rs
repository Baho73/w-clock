use std::time::{Duration, UNIX_EPOCH};

use base64::Engine as _;

use crate::tests::support::{multistatus, ok, SharedTransport, ScriptedTransport, PASSWORD, USER};
use crate::{
    CalendarError, Credentials, DavMethod, HttpRequest, HttpResponse, Limits, RetryAfter,
    TransportError, UrlRejection, YandexDav, YandexDiscovery,
};

const BASE: &str = "https://caldav.yandex.ru/";
const PRINCIPAL_PATH: &str = "/principals/users/user%40example.test/";
const HOME_PATH: &str = "/calendars/user%40example.test/";
const PRINCIPAL_URL: &str = "https://caldav.yandex.ru/principals/users/user%40example.test/";
const HOME_URL: &str = "https://caldav.yandex.ru/calendars/user%40example.test/";

fn principal_body(href: &str) -> Vec<u8> {
    multistatus(&format!(
        r#"<d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal><d:href>{href}</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
    ))
}

fn home_set_body(href: &str) -> Vec<u8> {
    multistatus(&format!(
        r#"<d:response><d:href>{href}</d:href><d:propstat><d:prop><c:calendar-home-set><d:href>{href}</d:href></c:calendar-home-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
    ))
}

fn run(
    responses: Vec<Result<HttpResponse, TransportError>>,
    limits: Limits,
) -> (Result<YandexDiscovery, CalendarError>, SharedTransport) {
    let transport = ScriptedTransport::new(responses);
    let credentials = Credentials::new(USER, PASSWORD).unwrap();
    let client = YandexDav::with_limits(transport.clone(), credentials, limits).unwrap();
    let result = client.discover();
    (result, transport)
}

fn first_error(body: impl Into<Vec<u8>>) -> CalendarError {
    let (result, _) = run(vec![ok(body.into())], Limits::default());
    result.unwrap_err()
}

#[test]
fn discovers_principal_home_and_calendars_with_decoded_names() {
    let first = concat!(
        r#"<?xml version="1.0" encoding="utf-8"?>"#,
        r#"<!-- comment before the root -->"#,
        r#"<multistatus xmlns="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">"#,
        r#"<response><href>/</href><propstat><prop><current-user-principal><href>/principals/users/user%40example.test/</href></current-user-principal></prop><status>HTTP/1.1 200 OK</status></propstat>"#,
        r#"<propstat><prop><displayname/></prop><status>HTTP/1.1 404 Not Found</status></propstat></response>"#,
        r#"</multistatus>"#,
    )
    .as_bytes()
    .to_vec();

    let second = concat!(
        r#"<?xml version="1.0"?>"#,
        r#"<x:multistatus xmlns:x="DAV:" xmlns:y="urn:ietf:params:xml:ns:caldav">"#,
        r#"<x:response><x:href>/principals/users/user%40example.test/</x:href>"#,
        r#"<x:propstat><x:prop><y:calendar-home-set><x:href>https://caldav.yandex.ru/calendars/user%40example.test/</x:href></y:calendar-home-set></x:prop>"#,
        r#"<x:status>HTTP/1.1 200 OK</x:status></x:propstat></x:response>"#,
        r#"</x:multistatus>"#,
    )
    .as_bytes()
    .to_vec();

    let third_inner = concat!(
        r#"<d:response><d:href>/calendars/user%40example.test/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype><d:displayname>Home</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
        r#"<d:response><d:href>/calendars/user%40example.test/work/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>Работа &amp; дом</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
        r#"<d:response><d:href>/calendars/user%40example.test/contacts/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><card:addressbook xmlns:card="urn:ietf:params:xml:ns:carddav"/></d:resourcetype><d:displayname>Contacts</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
        r#"<d:response><d:href>/calendars/user%40example.test/team/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>Team</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
        r#"<d:response><d:href>/calendars/user%40example.test/work/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>Duplicate</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
        r#"<d:response><d:href>/calendars/user%40example.test/hidden/</d:href><d:status>HTTP/1.1 403 Forbidden</d:status></d:response>"#,
        r#"<d:response><d:href>/calendars/user%40example.test/no-name/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat><d:propstat><d:prop><d:displayname/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>"#,
        r#"<d:response><d:href>https://caldav.yandex.ru/calendars/user%40example.test/absolute/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname><![CDATA[Отпуск <2026>]]></d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
        r#"<d:response><d:href>/calendars/user%40example.test/gone/</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response>"#,
    );
    let third = multistatus(third_inner);

    let transport = ScriptedTransport::new(vec![ok(first), ok(second), ok(third)]);
    let credentials = Credentials::new(USER, PASSWORD).unwrap();
    let client = YandexDav::new(transport.clone(), credentials);
    let discovery = client.discover().unwrap();

    assert_eq!(discovery.principal.as_str(), PRINCIPAL_URL);
    assert_eq!(discovery.home_set.as_str(), HOME_URL);
    let got: Vec<(String, Option<String>)> = discovery
        .calendars
        .iter()
        .map(|calendar| {
            (
                calendar.href.as_str().to_owned(),
                calendar.display_name.clone(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (
                format!("{HOME_URL}work/"),
                Some("Работа & дом".to_owned())
            ),
            (format!("{HOME_URL}team/"), Some("Team".to_owned())),
            (format!("{HOME_URL}no-name/"), None),
            (
                format!("{HOME_URL}absolute/"),
                Some("Отпуск <2026>".to_owned())
            ),
        ]
    );

    let requests = transport.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].url().as_str(), BASE);
    assert_eq!(requests[1].url().as_str(), PRINCIPAL_URL);
    assert_eq!(requests[2].url().as_str(), HOME_URL);
    assert!(requests
        .iter()
        .all(|request| request.method() == DavMethod::Propfind));
    assert_eq!(requests[0].header("depth"), Some("0"));
    assert_eq!(requests[1].header("Depth"), Some("0"));
    assert_eq!(requests[2].header("depth"), Some("1"));

    let expected_auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{PASSWORD}"))
    );
    for request in &requests {
        assert_eq!(request.header("authorization"), Some(expected_auth.as_str()));
        assert_eq!(
            request.header("content-type"),
            Some("application/xml; charset=utf-8")
        );
        assert!(request
            .header("accept")
            .unwrap()
            .contains("application/xml"));
    }
    let body0 = std::str::from_utf8(requests[0].body()).unwrap();
    let body1 = std::str::from_utf8(requests[1].body()).unwrap();
    let body2 = std::str::from_utf8(requests[2].body()).unwrap();
    assert!(body0.contains("current-user-principal"));
    assert!(body1.contains("calendar-home-set"));
    assert!(body2.contains("resourcetype") && body2.contains("displayname"));
    assert!(!body2.contains("calendar-data"));

    let request_debug = format!("{:?}{:?}{:?}", requests[0], requests[1], requests[2]);
    for sensitive in [USER, PASSWORD, expected_auth.as_str(), "user%40example.test"] {
        assert!(!request_debug.contains(sensitive));
    }
    let result_debug = format!("{discovery:?}");
    for sensitive in [USER, PASSWORD, "Работа", "work/", "Отпуск"] {
        assert!(!result_debug.contains(sensitive));
    }
}

#[test]
fn http_errors_are_typed_and_stop_after_one_request() {
    let retry_secs = RetryAfter::Seconds(120);
    let retry_date = RetryAfter::DateTime(UNIX_EPOCH + Duration::from_secs(1_445_412_480));
    let cases = vec![
        (401u16, None, CalendarError::Unauthorized),
        (403, None, CalendarError::Forbidden),
        (404, None, CalendarError::NotFound),
        (302, None, CalendarError::RedirectBlocked { status: 302 }),
        (204, None, CalendarError::UnexpectedStatus { status: 204 }),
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
        (
            503,
            None,
            CalendarError::RateLimited {
                status: 503,
                retry_after: None,
            },
        ),
    ];

    for (status, retry_after, expected) in cases {
        let mut response = HttpResponse::new(status, b"SECRET_BODY_MARKER".to_vec());
        response.retry_after = retry_after;
        let (result, transport) = run(vec![Ok(response)], Limits::default());
        let error = result.unwrap_err();
        assert_eq!(error, expected, "HTTP {status}");
        assert_eq!(transport.request_count(), 1, "HTTP {status}");
        let rendered = format!("{error:?} {error}");
        for sensitive in [USER, PASSWORD, "SECRET_BODY_MARKER"] {
            assert!(!rendered.contains(sensitive), "HTTP {status}");
        }
    }
}

#[test]
fn retry_after_values_are_parsed_and_typed() {
    assert_eq!(RetryAfter::parse("120"), Some(RetryAfter::Seconds(120)));
    assert_eq!(RetryAfter::parse("  0  "), Some(RetryAfter::Seconds(0)));
    let parsed = RetryAfter::parse(" Wed, 21 Oct 2015 07:28:00 GMT ").unwrap();
    assert_eq!(
        parsed,
        RetryAfter::DateTime(UNIX_EPOCH + Duration::from_secs(1_445_412_480))
    );
    for invalid in [
        "",
        "soon",
        "-1",
        "1.5",
        "999999999999999999999999999999999999999999",
    ] {
        assert_eq!(RetryAfter::parse(invalid), None, "{invalid}");
    }

    let now = UNIX_EPOCH + Duration::from_secs(1_000);
    assert_eq!(RetryAfter::Seconds(7).wait_from(now), Duration::from_secs(7));
    let future = UNIX_EPOCH + Duration::from_secs(1_060);
    assert_eq!(
        RetryAfter::DateTime(future).wait_from(now),
        Duration::from_secs(60)
    );
    assert_eq!(RetryAfter::DateTime(now).wait_from(future), Duration::ZERO);
}

#[test]
fn limits_and_credentials_are_validated_before_any_request() {
    let defaults = Limits::default();
    assert!(defaults.connect_timeout > Duration::ZERO);
    assert!(defaults.request_timeout > Duration::ZERO);
    assert_eq!(defaults.max_response_bytes, 8 * 1024 * 1024);
    assert!(defaults.validate().is_ok());
    for invalid in [
        Limits { connect_timeout: Duration::ZERO, ..defaults },
        Limits { request_timeout: Duration::ZERO, ..defaults },
        Limits { max_response_bytes: 0, ..defaults },
        Limits { max_href_bytes: 0, ..defaults },
    ] {
        assert_eq!(invalid.validate(), Err(CalendarError::InvalidLimits));
        assert!(matches!(
            crate::HttpsTransport::new(invalid),
            Err(CalendarError::InvalidLimits)
        ));
    }

    let transport = ScriptedTransport::new(Vec::<Result<HttpResponse, TransportError>>::new());
    let credentials = Credentials::new(USER, PASSWORD).unwrap();
    let credentials_debug = format!("{credentials:?}");
    assert_eq!(credentials_debug, "Credentials(<redacted>)");
    assert!(!credentials_debug.contains(USER));
    assert!(!credentials_debug.contains(PASSWORD));
    for (username, password) in [("", "x"), ("   ", "x"), (USER, "")] {
        assert_eq!(
            Credentials::new(username, password).unwrap_err(),
            CalendarError::InvalidCredentials
        );
    }
    assert!(Credentials::new(" u@example.test ", "pw").is_ok());

    let invalid_limits = Limits { max_response_bytes: 0, ..defaults };
    assert!(matches!(
        YandexDav::with_limits(transport.clone(), credentials.clone(), invalid_limits),
        Err(CalendarError::InvalidLimits)
    ));
    assert_eq!(transport.request_count(), 0);
    let client = YandexDav::new(transport.clone(), credentials);
    assert_eq!(client.limits(), &defaults);
    let client_debug = format!("{client:?}");
    assert!(!client_debug.contains(USER));
    assert!(!client_debug.contains(PASSWORD));
}

#[test]
fn oversized_responses_are_rejected_even_from_a_custom_transport() {
    let limit = 64usize;
    let limits = Limits {
        max_response_bytes: limit,
        ..Limits::default()
    };
    let (result, transport) = run(vec![ok(vec![b'x'; limit + 1])], limits);
    assert_eq!(
        result.unwrap_err(),
        CalendarError::Transport(TransportError::ResponseTooLarge { limit })
    );
    assert_eq!(transport.request_count(), 1);

    // Exactly the limit is accepted by the byte check and reaches the XML parser.
    let (result, _) = run(vec![ok(vec![b'x'; limit])], limits);
    assert_eq!(result.unwrap_err(), CalendarError::XmlMalformed);
}

#[test]
fn transport_errors_are_propagated_without_details() {
    let (result, transport) = run(
        vec![Err(TransportError::Timeout)],
        Limits::default(),
    );
    assert_eq!(
        result.unwrap_err(),
        CalendarError::Transport(TransportError::Timeout)
    );
    assert_eq!(transport.request_count(), 1);
}

#[test]
fn malformed_xml_is_typed_and_never_echoed() {
    let truncated = br#"<d:multistatus xmlns:d="DAV:">SECRET_XML_MARKER<d:response>"#.to_vec();
    let error = first_error(truncated);
    assert_eq!(error, CalendarError::XmlMalformed);
    assert!(!format!("{error:?} {error}").contains("SECRET_XML_MARKER"));

    assert_eq!(
        first_error(br#"<d:propfind xmlns:d="DAV:"/>"#.to_vec()),
        CalendarError::NotMultistatus
    );
    assert_eq!(
        first_error(br#"<multistatus xmlns="urn:not-dav"/>"#.to_vec()),
        CalendarError::NotMultistatus
    );
    assert_eq!(first_error(vec![0xff, 0xfe, 0x00]), CalendarError::XmlMalformed);
    assert_eq!(first_error(b"not xml".to_vec()), CalendarError::XmlMalformed);
    assert_eq!(first_error(Vec::new()), CalendarError::XmlMalformed);
    assert_eq!(
        first_error(
            br#"<d:multistatus xmlns:d="DAV:"><d:displayname>&nope;</d:displayname></d:multistatus>"#
                .to_vec()
        ),
        CalendarError::XmlMalformed
    );
    assert_eq!(
        first_error(
            br#"<d:multistatus xmlns:d="DAV:"/><d:multistatus xmlns:d="DAV:"/>"#.to_vec()
        ),
        CalendarError::XmlMalformed
    );
    assert_eq!(first_error(multistatus("")), CalendarError::MissingPrincipal);
}

#[test]
fn dtds_are_forbidden() {
    let dtd = br#"<?xml version="1.0"?><!DOCTYPE multistatus [<!ENTITY xxe "SECRET_DTD_MARKER">]><d:multistatus xmlns:d="DAV:">&xxe;</d:multistatus>"#.to_vec();
    let error = first_error(dtd);
    assert_eq!(error, CalendarError::XmlDtdForbidden);
    assert!(!format!("{error:?} {error}").contains("SECRET_DTD_MARKER"));
}

#[test]
fn xml_depth_and_element_count_are_bounded() {
    let mut deep = String::from(r#"<d:multistatus xmlns:d="DAV:">"#);
    for _ in 0..70 {
        deep.push_str("<d:x>");
    }
    for _ in 0..70 {
        deep.push_str("</d:x>");
    }
    deep.push_str("</d:multistatus>");
    assert_eq!(first_error(deep.into_bytes()), CalendarError::XmlTooComplex);

    let mut many = String::from(r#"<d:multistatus xmlns:d="DAV:">"#);
    for _ in 0..100_000 {
        many.push_str("<d:x/>");
    }
    many.push_str("</d:multistatus>");
    assert_eq!(first_error(many.into_bytes()), CalendarError::XmlTooComplex);
}

#[test]
fn missing_or_failed_discovery_properties_are_visible() {
    let without_property = multistatus(
        r#"<d:response><d:href>/</d:href><d:propstat><d:prop><d:displayname>x</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
    );
    assert_eq!(first_error(without_property), CalendarError::MissingPrincipal);

    let not_found = multistatus(
        r#"<d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>"#,
    );
    assert_eq!(first_error(not_found), CalendarError::MissingPrincipal);

    let failed_propstat = multistatus(
        r#"<d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal/></d:prop><d:status>HTTP/1.1 500 Internal Server Error</d:status></d:propstat></d:response>"#,
    );
    assert_eq!(
        first_error(failed_propstat),
        CalendarError::UnexpectedStatus { status: 500 }
    );

    let unauthenticated = multistatus(
        r#"<d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal><d:unauthenticated/></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
    );
    assert_eq!(first_error(unauthenticated), CalendarError::Unauthorized);

    let response_forbidden = multistatus(
        r#"<d:response><d:href>/</d:href><d:status>HTTP/1.1 403 Forbidden</d:status></d:response>"#,
    );
    assert_eq!(first_error(response_forbidden), CalendarError::Forbidden);

    let response_500 = multistatus(
        r#"<d:response><d:href>/</d:href><d:status>HTTP/1.1 500 Internal Server Error</d:status></d:response>"#,
    );
    assert_eq!(
        first_error(response_500),
        CalendarError::UnexpectedStatus { status: 500 }
    );

    let bad_status = multistatus(
        r#"<d:response><d:href>/</d:href><d:status>200 OK</d:status></d:response>"#,
    );
    assert_eq!(
        first_error(bad_status),
        CalendarError::InvalidDavResponse("DAV status protocol")
    );

    let missing_href = multistatus(
        r#"<d:response><d:status>HTTP/1.1 200 OK</d:status></d:response>"#,
    );
    assert_eq!(
        first_error(missing_href),
        CalendarError::InvalidDavResponse("response href")
    );

    let empty_response = multistatus(r#"<d:response><d:href>/</d:href></d:response>"#);
    assert_eq!(
        first_error(empty_response),
        CalendarError::InvalidDavResponse("response status")
    );

    let missing_propstat_status = multistatus(
        r#"<d:response><d:href>/</d:href><d:propstat><d:prop/></d:propstat></d:response>"#,
    );
    assert_eq!(
        first_error(missing_propstat_status),
        CalendarError::InvalidDavResponse("propstat status")
    );

    let conflicting = multistatus(concat!(
        r#"<d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal><d:href>/principals/users/a%40example.test/</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
        r#"<d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal><d:href>/principals/users/b%40example.test/</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
    ));
    assert_eq!(
        first_error(conflicting),
        CalendarError::InvalidDavResponse("conflicting property hrefs")
    );
}

#[test]
fn hostile_or_invalid_discovered_hrefs_never_become_requests() {
    let hostile = "https://evil.test/SECRET_HREF_MARKER";
    let principal = multistatus(&format!(
        r#"<d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal><d:href>{hostile}</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
    ));
    let error = first_error(principal);
    assert_eq!(error, CalendarError::InvalidUrl(UrlRejection::Host));
    assert!(!format!("{error:?} {error}").contains("evil.test"));
    assert!(!format!("{error:?} {error}").contains("SECRET_HREF_MARKER"));

    let (result, transport) = run(
        vec![
            ok(principal_body(PRINCIPAL_PATH)),
            ok(home_set_body("https://evil.test/home/")),
        ],
        Limits::default(),
    );
    assert_eq!(
        result.unwrap_err(),
        CalendarError::InvalidUrl(UrlRejection::Host)
    );
    assert_eq!(transport.request_count(), 2);

    let (result, transport) = run(
        vec![
            ok(principal_body(PRINCIPAL_PATH)),
            ok(multistatus("")),
        ],
        Limits::default(),
    );
    assert_eq!(result.unwrap_err(), CalendarError::MissingCalendarHomeSet);
    assert_eq!(transport.request_count(), 2);
}

#[test]
fn calendar_listing_failures_are_not_partial_success() {
    let good_principal = principal_body(PRINCIPAL_PATH);
    let good_home = home_set_body(HOME_PATH);
    let good_calendar = r#"<d:response><d:href>/calendars/user%40example.test/good/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#;
    let failed_calendar = r#"<d:response><d:href>/calendars/user%40example.test/failed/</d:href><d:propstat><d:prop><d:resourcetype/></d:prop><d:status>HTTP/1.1 500 Internal Server Error</d:status></d:propstat></d:response>"#;
    let mixed = multistatus(&format!("{good_calendar}{failed_calendar}"));
    let (result, transport) = run(
        vec![ok(good_principal.clone()), ok(good_home.clone()), ok(mixed)],
        Limits::default(),
    );
    assert_eq!(
        result.unwrap_err(),
        CalendarError::UnexpectedStatus { status: 500 }
    );
    assert_eq!(transport.request_count(), 3);

    let unauthorized = multistatus(
        r#"<d:response><d:href>/calendars/user%40example.test/private/</d:href><d:status>HTTP/1.1 401 Unauthorized</d:status></d:response>"#,
    );
    let (result, _) = run(
        vec![
            ok(good_principal.clone()),
            ok(good_home.clone()),
            ok(unauthorized),
        ],
        Limits::default(),
    );
    assert_eq!(result.unwrap_err(), CalendarError::Unauthorized);

    // Even an entry that would be skipped must pass the href policy first.
    let hostile_list = multistatus(
        r#"<d:response><d:href>https://evil.test/leak/</d:href><d:status>HTTP/1.1 403 Forbidden</d:status></d:response>"#,
    );
    let (result, _) = run(
        vec![ok(good_principal), ok(good_home), ok(hostile_list)],
        Limits::default(),
    );
    assert_eq!(
        result.unwrap_err(),
        CalendarError::InvalidUrl(UrlRejection::Host)
    );
}

#[test]
fn report_method_and_percent_encoded_hrefs_are_ready_for_the_next_task() {
    assert_eq!(DavMethod::Propfind.as_str(), "PROPFIND");
    assert_eq!(DavMethod::Report.as_str(), "REPORT");
    assert_eq!(DavMethod::Get.as_str(), "GET");
    let request_shape = HttpRequest {
        method: DavMethod::Report,
        url: url::Url::parse(HOME_URL).unwrap(),
        headers: Vec::new(),
        body: Vec::new(),
    };
    assert_eq!(request_shape.method().as_str(), "REPORT");
    let encoded = multistatus(
        r#"<d:response><d:href>/calendars/user%40example.test/work%20here/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
    );
    let (result, _) = run(
        vec![
            ok(principal_body(PRINCIPAL_PATH)),
            ok(home_set_body(HOME_PATH)),
            ok(encoded),
        ],
        Limits::default(),
    );
    let calendars = result.unwrap().calendars;
    assert_eq!(calendars.len(), 1);
    assert_eq!(
        calendars[0].href.as_str(),
        "https://caldav.yandex.ru/calendars/user%40example.test/work%20here/"
    );
}


#[test]
fn outer_response_href_is_validated_for_principal_and_home_set() {
    let evil_principal = multistatus(
        r#"<d:response><d:href>https://evil.test/SECRET_HREF_MARKER</d:href><d:propstat><d:prop><d:current-user-principal><d:href>/principals/users/user%40example.test/</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
    );
    let (result, transport) = run(vec![ok(evil_principal)], Limits::default());
    let error = result.unwrap_err();
    assert_eq!(error, CalendarError::InvalidUrl(UrlRejection::Host));
    assert_eq!(transport.request_count(), 1);
    let rendered = format!("{error:?} {error}");
    assert!(!rendered.contains("evil.test"));
    assert!(!rendered.contains("SECRET_HREF_MARKER"));

    let evil_home = format!(
        r#"<d:response><d:href>https://evil.test/SECRET_HREF_MARKER</d:href><d:propstat><d:prop><c:calendar-home-set><d:href>{HOME_PATH}</d:href></c:calendar-home-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
    );
    let (result, transport) = run(
        vec![
            ok(principal_body(PRINCIPAL_PATH)),
            ok(multistatus(&evil_home)),
        ],
        Limits::default(),
    );
    let error = result.unwrap_err();
    assert_eq!(error, CalendarError::InvalidUrl(UrlRejection::Host));
    assert_eq!(transport.request_count(), 2);
    assert!(!format!("{error:?} {error}").contains("evil.test"));
}

fn principal_with_extra_propstat(status: u16, failure_first: bool) -> Vec<u8> {
    let good = r#"<d:propstat><d:prop><d:current-user-principal><d:href>/principals/users/user%40example.test/</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>"#.to_owned();
    let bad = format!(
        r#"<d:propstat><d:prop><d:displayname>SECRET_NAME_MARKER</d:displayname></d:prop><d:status>HTTP/1.1 {status} Failure</d:status></d:propstat>"#
    );
    let (first, second) = if failure_first { (bad, good) } else { (good, bad) };
    multistatus(&format!(
        r#"<d:response><d:href>/</d:href>{first}{second}</d:response>"#
    ))
}

fn home_with_extra_propstat(status: u16, failure_first: bool) -> Vec<u8> {
    let good = format!(
        r#"<d:propstat><d:prop><c:calendar-home-set><d:href>{HOME_PATH}</d:href></c:calendar-home-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>"#
    );
    let bad = format!(
        r#"<d:propstat><d:prop><d:displayname>SECRET_NAME_MARKER</d:displayname></d:prop><d:status>HTTP/1.1 {status} Failure</d:status></d:propstat>"#
    );
    let (first, second) = if failure_first { (bad, good) } else { (good, bad) };
    multistatus(&format!(
        r#"<d:response><d:href>{HOME_PATH}</d:href>{first}{second}</d:response>"#
    ))
}

fn mixed_status_expectation(status: u16) -> CalendarError {
    match status {
        401 => CalendarError::Unauthorized,
        403 => CalendarError::Forbidden,
        404 => CalendarError::NotFound,
        429 | 503 => CalendarError::RateLimited {
            status,
            retry_after: None,
        },
        _ => CalendarError::UnexpectedStatus { status },
    }
}

#[test]
fn failed_propstat_is_not_hidden_by_a_found_property_in_either_order() {
    for status in [401u16, 429, 503, 500] {
        for failure_first in [true, false] {
            let principal = principal_with_extra_propstat(status, failure_first);
            let (result, transport) = run(vec![ok(principal)], Limits::default());
            let error = result.unwrap_err();
            assert_eq!(error, mixed_status_expectation(status), "principal {status} first={failure_first}");
            assert_eq!(transport.request_count(), 1);
            assert!(!format!("{error:?} {error}").contains("SECRET_NAME_MARKER"));

            let home = home_with_extra_propstat(status, failure_first);
            let (result, transport) = run(
                vec![ok(principal_body(PRINCIPAL_PATH)), ok(home)],
                Limits::default(),
            );
            let error = result.unwrap_err();
            assert_eq!(error, mixed_status_expectation(status), "home {status} first={failure_first}");
            assert_eq!(transport.request_count(), 2);
            assert!(!format!("{error:?} {error}").contains("SECRET_NAME_MARKER"));
        }
    }

    // A failed optional displayname is merely absent; with the required
    // property present in a successful propstat the order does not matter.
    for status in [403u16, 404, 409] {
        for failure_first in [true, false] {
            let (result, transport) = run(
                vec![
                    ok(principal_with_extra_propstat(status, failure_first)),
                    ok(home_with_extra_propstat(status, failure_first)),
                    ok(multistatus("")),
                ],
                Limits::default(),
            );
            let discovery = result.unwrap_or_else(|error| panic!("{status} first={failure_first}: {error}"));
            assert_eq!(discovery.principal.as_str(), PRINCIPAL_URL);
            assert_eq!(discovery.home_set.as_str(), HOME_URL);
            assert!(discovery.calendars.is_empty());
            assert_eq!(transport.request_count(), 3);
        }
    }

    // A refusal of the required property is typed as access denial, not as
    // an absent optional property.
    let denied_principal = multistatus(
        r#"<d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal/></d:prop><d:status>HTTP/1.1 403 Forbidden</d:status></d:propstat></d:response>"#,
    );
    assert_eq!(first_error(denied_principal), CalendarError::Forbidden);

    let denied_home = multistatus(
        &format!(
            r#"<d:response><d:href>{HOME_PATH}</d:href><d:propstat><d:prop><c:calendar-home-set/></d:prop><d:status>HTTP/1.1 403 Forbidden</d:status></d:propstat></d:response>"#
        ),
    );
    let (result, transport) = run(
        vec![ok(principal_body(PRINCIPAL_PATH)), ok(denied_home)],
        Limits::default(),
    );
    assert_eq!(result.unwrap_err(), CalendarError::Forbidden);
    assert_eq!(transport.request_count(), 2);

    // A 403 for an optional property alone does not make the required
    // principal property a Forbidden; it is still missing.
    let optional_only = multistatus(
        r#"<d:response><d:href>/</d:href><d:propstat><d:prop><d:displayname/></d:prop><d:status>HTTP/1.1 403 Forbidden</d:status></d:propstat></d:response>"#,
    );
    assert_eq!(first_error(optional_only), CalendarError::MissingPrincipal);

    let denied_principal_with_optional = multistatus(
        r#"<d:response><d:href>/</d:href><d:propstat><d:prop><d:displayname>name</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat><d:propstat><d:prop><d:current-user-principal/></d:prop><d:status>HTTP/1.1 403 Forbidden</d:status></d:propstat></d:response>"#,
    );
    assert_eq!(first_error(denied_principal_with_optional), CalendarError::Forbidden);
}

#[test]
fn response_level_failure_after_a_found_property_is_not_ignored() {
    let good = r#"<d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal><d:href>/principals/users/user%40example.test/</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#;
    for status in [401u16, 403, 429, 503, 500] {
        let failed = format!(
            r#"<d:response><d:href>/</d:href><d:status>HTTP/1.1 {status} Failure</d:status></d:response>"#
        );
        for failure_last in [true, false] {
            let body = if failure_last {
                format!("{good}{failed}")
            } else {
                format!("{failed}{good}")
            };
            let (result, transport) = run(vec![ok(multistatus(&body))], Limits::default());
            assert_eq!(
                result.unwrap_err(),
                mixed_status_expectation(status),
                "response status {status} after={failure_last}"
            );
            assert_eq!(transport.request_count(), 1);
        }
    }
}

#[test]
fn failed_home_set_root_is_not_an_empty_calendar_list() {
    let good_principal = principal_body(PRINCIPAL_PATH);
    let good_home = home_set_body(HOME_PATH);

    for (status, expected) in [
        (403u16, CalendarError::Forbidden),
        (404, CalendarError::NotFound),
    ] {
        let root = multistatus(&format!(
            r#"<d:response><d:href>{HOME_PATH}</d:href><d:status>HTTP/1.1 {status} Failure</d:status></d:response>"#
        ));
        let (result, transport) = run(
            vec![
                ok(good_principal.clone()),
                ok(good_home.clone()),
                ok(root),
            ],
            Limits::default(),
        );
        assert_eq!(result.unwrap_err(), expected, "response status {status}");
        assert_eq!(transport.request_count(), 3);

        let root = multistatus(&format!(
            r#"<d:response><d:href>{HOME_PATH}</d:href><d:propstat><d:prop><d:resourcetype/></d:prop><d:status>HTTP/1.1 {status} Failure</d:status></d:propstat></d:response>"#
        ));
        let (result, transport) = run(
            vec![
                ok(good_principal.clone()),
                ok(good_home.clone()),
                ok(root),
            ],
            Limits::default(),
        );
        assert_eq!(result.unwrap_err(), expected, "propstat status {status}");
        assert_eq!(transport.request_count(), 3);
    }

    let valid_child = r#"<d:response><d:href>/calendars/user%40example.test/work/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#;
    let forbidden_root = r#"<d:response><d:href>/calendars/user%40example.test/</d:href><d:status>HTTP/1.1 403 Forbidden</d:status></d:response>"#;
    let (result, transport) = run(
        vec![
            ok(good_principal),
            ok(good_home),
            ok(multistatus(&format!("{forbidden_root}{valid_child}"))),
        ],
        Limits::default(),
    );
    assert_eq!(result.unwrap_err(), CalendarError::Forbidden);
    assert_eq!(transport.request_count(), 3);
}

fn nested_multistatus(levels: usize, self_closing_leaf: bool) -> Vec<u8> {
    assert!(levels >= 1);
    let mut xml = String::from(r#"<d:multistatus xmlns:d="DAV:">"#);
    if levels >= 2 {
        let wrappers = levels - 2;
        for _ in 0..wrappers {
            xml.push_str("<d:x>");
        }
        if self_closing_leaf {
            xml.push_str("<d:x/>");
        } else {
            xml.push_str("<d:x></d:x>");
        }
        for _ in 0..wrappers {
            xml.push_str("</d:x>");
        }
    }
    xml.push_str("</d:multistatus>");
    xml.into_bytes()
}

#[test]
fn xml_depth_boundary_is_64_for_paired_and_self_closing_elements() {
    for self_closing_leaf in [false, true] {
        assert_eq!(
            first_error(nested_multistatus(64, self_closing_leaf)),
            CalendarError::MissingPrincipal,
            "depth 64 self_closing={self_closing_leaf}"
        );
        assert_eq!(
            first_error(nested_multistatus(65, self_closing_leaf)),
            CalendarError::XmlTooComplex,
            "depth 65 self_closing={self_closing_leaf}"
        );
    }
}

#[test]
fn dtds_timeouts_and_size_limits_apply_at_later_discovery_steps() {
    let good_principal = principal_body(PRINCIPAL_PATH);
    let good_home = home_set_body(HOME_PATH);
    let dtd = br#"<?xml version="1.0"?><!DOCTYPE multistatus [<!ENTITY xxe "SECRET_DTD_MARKER">]><d:multistatus xmlns:d="DAV:"/>"#.to_vec();

    let (result, transport) = run(
        vec![ok(good_principal.clone()), ok(dtd.clone())],
        Limits::default(),
    );
    assert_eq!(result.unwrap_err(), CalendarError::XmlDtdForbidden);
    assert_eq!(transport.request_count(), 2);
    let (result, transport) = run(
        vec![
            ok(good_principal.clone()),
            ok(good_home.clone()),
            ok(dtd),
        ],
        Limits::default(),
    );
    assert_eq!(result.unwrap_err(), CalendarError::XmlDtdForbidden);
    assert_eq!(transport.request_count(), 3);

    let (result, transport) = run(
        vec![ok(good_principal.clone()), Err(TransportError::Timeout)],
        Limits::default(),
    );
    assert_eq!(
        result.unwrap_err(),
        CalendarError::Transport(TransportError::Timeout)
    );
    assert_eq!(transport.request_count(), 2);
    let (result, transport) = run(
        vec![
            ok(good_principal.clone()),
            ok(good_home.clone()),
            Err(TransportError::Timeout),
        ],
        Limits::default(),
    );
    assert_eq!(
        result.unwrap_err(),
        CalendarError::Transport(TransportError::Timeout)
    );
    assert_eq!(transport.request_count(), 3);

    let limit = good_principal.len().max(good_home.len());
    let limits = Limits {
        max_response_bytes: limit,
        ..Limits::default()
    };
    let oversized = vec![b'x'; limit + 1];
    let (result, transport) = run(
        vec![ok(good_principal.clone()), ok(oversized.clone())],
        limits,
    );
    assert_eq!(
        result.unwrap_err(),
        CalendarError::Transport(TransportError::ResponseTooLarge { limit })
    );
    assert_eq!(transport.request_count(), 2);
    let (result, transport) = run(
        vec![
            ok(good_principal.clone()),
            ok(good_home.clone()),
            ok(oversized),
        ],
        limits,
    );
    assert_eq!(
        result.unwrap_err(),
        CalendarError::Transport(TransportError::ResponseTooLarge { limit })
    );
    assert_eq!(transport.request_count(), 3);
}

#[test]
fn full_domain_login_is_used_verbatim_for_basic_auth() {
    let username = "ivan.petrov@company.example";
    let password = "app-password-SECRET-42";
    let transport = ScriptedTransport::new(vec![
        ok(principal_body(PRINCIPAL_PATH)),
        ok(home_set_body(HOME_PATH)),
        ok(multistatus("")),
    ]);
    let credentials = Credentials::new(format!("  {username}  "), password).unwrap();
    let credentials_debug = format!("{credentials:?}");
    assert!(!credentials_debug.contains(username));
    assert!(!credentials_debug.contains(password));

    let client = YandexDav::new(transport.clone(), credentials);
    let discovery = client.discover().unwrap();
    assert!(discovery.calendars.is_empty());
    let requests = transport.requests();
    assert_eq!(requests.len(), 3);
    let encoded = base64::engine::general_purpose::STANDARD
        .encode(format!("{username}:{password}"));
    let expected = format!("Basic {encoded}");
    for request in &requests {
        assert_eq!(request.header("authorization"), Some(expected.as_str()));
        let rendered = format!("{request:?}");
        assert!(!rendered.contains(username));
        assert!(!rendered.contains(password));
        assert!(!rendered.contains(&expected));
    }
    let discovery_debug = format!("{discovery:?}");
    assert!(!discovery_debug.contains(username));
    assert!(!discovery_debug.contains("company.example"));
}

#[test]
fn limited_calendar_listing_is_not_an_empty_or_partial_success() {
    let calendar = r#"<d:response><d:href>/calendars/user%40example.test/work/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#;
    for marker in [
        "<d:limit><d:nresults>1</d:nresults></d:limit>".to_owned(),
        "<c:number-of-matches-within-limits/>".to_owned(),
    ] {
        let body = multistatus(&format!("{calendar}{marker}"));
        let (result, transport) = run(
            vec![
                ok(principal_body(PRINCIPAL_PATH)),
                ok(home_set_body(HOME_PATH)),
                ok(body),
            ],
            Limits::default(),
        );
        assert_eq!(
            result.unwrap_err(),
            CalendarError::IncompleteResponse("result limit exceeded")
        );
        assert_eq!(transport.request_count(), 3);
    }
}


#[test]
fn credentials_require_one_complete_address_without_whitespace_or_colons() {
    for username in [
        "user",
        "user@",
        "@example.test",
        "@",
        "a@b@c",
        "user@@example.test",
        "user name@example.test",
        " user @example.test ",
        "user@exam ple.test",
        "user\t@example.test",
        "user@\nexample.test",
        "user@exa\u{00a0}mple.test",
        "user@exa\u{0}mple.test",
        "user:name@example.test",
        "user@example.test:443",
        "\u{7}user@example.test",
    ] {
        assert_eq!(
            Credentials::new(username, "pw").unwrap_err(),
            CalendarError::InvalidCredentials,
            "{username:?}"
        );
    }
    for username in [
        "user@example.test",
        "user@company.example",
        "user.name+tag@company",
        " u@example.test ",
        "user@localhost",
    ] {
        assert!(
            Credentials::new(username, "pw").is_ok(),
            "valid full address rejected: {username:?}"
        );
    }
    assert_eq!(
        Credentials::new("user@example.test", "").unwrap_err(),
        CalendarError::InvalidCredentials
    );
}

#[test]
fn contradictory_200_and_403_for_the_same_required_property_are_rejected() {
    let principal_ok = r#"<d:propstat><d:prop><d:current-user-principal><d:href>/principals/users/user%40example.test/</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>"#;
    let principal_403 = r#"<d:propstat><d:prop><d:current-user-principal><d:href>/principals/users/user%40example.test/</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 403 Forbidden</d:status></d:propstat>"#;
    for failure_first in [true, false] {
        let body = if failure_first {
            format!("{principal_403}{principal_ok}")
        } else {
            format!("{principal_ok}{principal_403}")
        };
        let response = multistatus(&format!(
            r#"<d:response><d:href>/</d:href>{body}</d:response>"#
        ));
        let (result, transport) = run(vec![ok(response)], Limits::default());
        assert_eq!(
            result.unwrap_err(),
            CalendarError::Forbidden,
            "principal conflict order {failure_first}"
        );
        assert_eq!(transport.request_count(), 1);
    }

    let home_ok = format!(
        r#"<d:propstat><d:prop><c:calendar-home-set><d:href>{HOME_PATH}</d:href></c:calendar-home-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>"#
    );
    let home_403 = format!(
        r#"<d:propstat><d:prop><c:calendar-home-set><d:href>{HOME_PATH}</d:href></c:calendar-home-set></d:prop><d:status>HTTP/1.1 403 Forbidden</d:status></d:propstat>"#
    );
    for failure_first in [true, false] {
        let (first, second) = if failure_first {
            (home_403.clone(), home_ok.clone())
        } else {
            (home_ok.clone(), home_403.clone())
        };
        let body = format!("{first}{second}");
        let response = multistatus(&format!(
            r#"<d:response><d:href>{HOME_PATH}</d:href>{body}</d:response>"#
        ));
        let (result, transport) = run(
            vec![ok(principal_body(PRINCIPAL_PATH)), ok(response)],
            Limits::default(),
        );
        assert_eq!(
            result.unwrap_err(),
            CalendarError::Forbidden,
            "home-set conflict order {failure_first}"
        );
        assert_eq!(transport.request_count(), 2);
    }
}

fn listing_run(listing: &str) -> (Result<YandexDiscovery, CalendarError>, SharedTransport) {
    run(
        vec![
            ok(principal_body(PRINCIPAL_PATH)),
            ok(home_set_body(HOME_PATH)),
            ok(multistatus(listing)),
        ],
        Limits::default(),
    )
}

#[test]
fn missing_or_409_resourcetype_fails_the_whole_listing() {
    let display_only = r#"<d:response><d:href>/calendars/user%40example.test/display-only/</d:href><d:propstat><d:prop><d:displayname>Display only</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#;
    let (result, transport) = listing_run(display_only);
    assert_eq!(
        result.unwrap_err(),
        CalendarError::IncompleteResponse("missing resourcetype")
    );
    assert_eq!(transport.request_count(), 3);

    let valid_calendar = r#"<d:response><d:href>/calendars/user%40example.test/work/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#;
    for listing in [
        format!("{valid_calendar}{display_only}"),
        format!("{display_only}{valid_calendar}"),
    ] {
        let (result, _) = listing_run(&listing);
        assert_eq!(
            result.unwrap_err(),
            CalendarError::IncompleteResponse("missing resourcetype"),
            "a partial calendar list must not succeed"
        );
    }

    let root_without_type = format!(
        r#"<d:response><d:href>{HOME_PATH}</d:href><d:propstat><d:prop><d:displayname>Home</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
    );
    let (result, _) = listing_run(&root_without_type);
    assert_eq!(
        result.unwrap_err(),
        CalendarError::IncompleteResponse("missing resourcetype")
    );

    for failure_first in [false, true] {
        let ok = r#"<d:propstat><d:prop><d:displayname>Display only</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>"#;
        let conflict = r#"<d:propstat><d:prop><d:resourcetype/></d:prop><d:status>HTTP/1.1 409 Conflict</d:status></d:propstat>"#;
        let body = if failure_first {
            format!("{conflict}{ok}")
        } else {
            format!("{ok}{conflict}")
        };
        let response = format!(
            r#"<d:response><d:href>/calendars/user%40example.test/conflict/</d:href>{body}</d:response>"#
        );
        let (result, transport) = listing_run(&response);
        assert_eq!(
            result.unwrap_err(),
            CalendarError::IncompleteResponse("missing resourcetype"),
            "409 resourcetype order {failure_first}"
        );
        assert_eq!(transport.request_count(), 3);
    }
}

#[test]
fn contradictory_resourcetype_200_and_403_is_rejected() {
    let ok = r#"<d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>"#;
    let forbidden = r#"<d:propstat><d:prop><d:resourcetype/></d:prop><d:status>HTTP/1.1 403 Forbidden</d:status></d:propstat>"#;
    for failure_first in [false, true] {
        let body = if failure_first {
            format!("{forbidden}{ok}")
        } else {
            format!("{ok}{forbidden}")
        };
        let response = format!(
            r#"<d:response><d:href>/calendars/user%40example.test/work/</d:href>{body}</d:response>"#
        );
        let (result, transport) = listing_run(&response);
        assert_eq!(
            result.unwrap_err(),
            CalendarError::Forbidden,
            "resourcetype conflict order {failure_first}"
        );
        assert_eq!(transport.request_count(), 3);
    }
}

#[test]
fn valid_empty_listing_and_inaccessible_children_remain_accepted() {
    let (result, transport) = listing_run("");
    assert!(result.unwrap().calendars.is_empty());
    assert_eq!(transport.request_count(), 3);

    let root_only = format!(
        r#"<d:response><d:href>{HOME_PATH}</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
    );
    let (result, _) = listing_run(&root_only);
    assert!(result.unwrap().calendars.is_empty());

    for status in [403u16, 404] {
        let inaccessible = format!(
            r#"<d:response><d:href>/calendars/user%40example.test/hidden/</d:href><d:propstat><d:prop><d:resourcetype/></d:prop><d:status>HTTP/1.1 {status} Failure</d:status></d:propstat><d:propstat><d:prop><d:displayname>Hidden</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
        );
        let (result, _) = listing_run(&inaccessible);
        assert!(
            result.unwrap().calendars.is_empty(),
            "child propstat {status} must stay skipped"
        );

        let inaccessible_response = format!(
            r#"<d:response><d:href>/calendars/user%40example.test/hidden/</d:href><d:status>HTTP/1.1 {status} Failure</d:status></d:response>"#
        );
        let (result, _) = listing_run(&inaccessible_response);
        assert!(
            result.unwrap().calendars.is_empty(),
            "child response {status} must stay skipped"
        );
    }
}

fn principal_property_conflict(status: u16, failure_first: bool) -> Vec<u8> {
    let good = r#"<d:propstat><d:prop><d:current-user-principal><d:href>/principals/users/user%40example.test/</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>"#;
    let failed = format!(
        r#"<d:propstat><d:prop><d:current-user-principal/></d:prop><d:status>HTTP/1.1 {status} Failure</d:status></d:propstat>"#
    );
    let body = if failure_first {
        format!("{failed}{good}")
    } else {
        format!("{good}{failed}")
    };
    multistatus(&format!(
        r#"<d:response><d:href>/</d:href>{body}</d:response>"#
    ))
}

fn home_property_conflict(status: u16, failure_first: bool) -> Vec<u8> {
    let good = format!(
        r#"<d:propstat><d:prop><c:calendar-home-set><d:href>{HOME_PATH}</d:href></c:calendar-home-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>"#
    );
    let failed = format!(
        r#"<d:propstat><d:prop><c:calendar-home-set/></d:prop><d:status>HTTP/1.1 {status} Failure</d:status></d:propstat>"#
    );
    let body = if failure_first {
        format!("{failed}{good}")
    } else {
        format!("{good}{failed}")
    };
    multistatus(&format!(
        r#"<d:response><d:href>{HOME_PATH}</d:href>{body}</d:response>"#
    ))
}

#[test]
fn required_property_contradictions_at_principal_and_home_keep_typed_errors() {
    let conflict = CalendarError::InvalidDavResponse("contradictory property status");
    for status in [401u16, 403, 404, 409, 429, 503, 500] {
        let expected = match status {
            404 | 409 => conflict.clone(),
            _ => mixed_status_expectation(status),
        };
        for failure_first in [true, false] {
            let (result, transport) = run(
                vec![ok(principal_property_conflict(status, failure_first))],
                Limits::default(),
            );
            assert_eq!(
                result.unwrap_err(),
                expected,
                "principal {status} first={failure_first}"
            );
            assert_eq!(
                transport.request_count(),
                1,
                "principal {status} first={failure_first}"
            );

            let (result, transport) = run(
                vec![
                    ok(principal_body(PRINCIPAL_PATH)),
                    ok(home_property_conflict(status, failure_first)),
                ],
                Limits::default(),
            );
            assert_eq!(
                result.unwrap_err(),
                expected,
                "home-set {status} first={failure_first}"
            );
            assert_eq!(
                transport.request_count(),
                2,
                "home-set {status} first={failure_first}"
            );
        }
    }

    // Only a success contradicted by a failure is an error; without the
    // successful copy the required property is still simply missing.
    for status in [404u16, 409] {
        let only_failed = multistatus(&format!(
            r#"<d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal/></d:prop><d:status>HTTP/1.1 {status} Failure</d:status></d:propstat></d:response>"#
        ));
        assert_eq!(first_error(only_failed), CalendarError::MissingPrincipal);
    }
}

#[test]
fn required_resourcetype_contradictions_keep_typed_errors_in_either_order() {
    let good = r#"<d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>"#;
    for status in [401u16, 403, 404, 409, 429, 503, 500] {
        let expected = match status {
            404 | 409 => CalendarError::IncompleteResponse("missing resourcetype"),
            _ => mixed_status_expectation(status),
        };
        for failure_first in [true, false] {
            let failed = format!(
                r#"<d:propstat><d:prop><d:resourcetype/></d:prop><d:status>HTTP/1.1 {status} Failure</d:status></d:propstat>"#
            );
            let body = if failure_first {
                format!("{failed}{good}")
            } else {
                format!("{good}{failed}")
            };
            let response = format!(
                r#"<d:response><d:href>/calendars/user%40example.test/work/</d:href>{body}</d:response>"#
            );
            let (result, transport) = listing_run(&response);
            assert_eq!(
                result.unwrap_err(),
                expected,
                "resourcetype {status} first={failure_first}"
            );
            assert_eq!(
                transport.request_count(),
                3,
                "resourcetype {status} first={failure_first}"
            );
        }
    }
}

#[test]
fn failed_optional_displayname_does_not_contradict_a_successful_resourcetype() {
    let good = r#"<d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>"#;
    for status in [403u16, 404, 409] {
        for failure_first in [true, false] {
            let failed = format!(
                r#"<d:propstat><d:prop><d:displayname/></d:prop><d:status>HTTP/1.1 {status} Failure</d:status></d:propstat>"#
            );
            let body = if failure_first {
                format!("{failed}{good}")
            } else {
                format!("{good}{failed}")
            };
            let response = format!(
                r#"<d:response><d:href>/calendars/user%40example.test/work/</d:href>{body}</d:response>"#
            );
            let (result, transport) = listing_run(&response);
            let calendars = result
                .unwrap_or_else(|error| {
                    panic!("displayname {status} first={failure_first}: {error}")
                })
                .calendars;
            assert_eq!(calendars.len(), 1, "displayname {status} first={failure_first}");
            assert_eq!(calendars[0].display_name, None);
            assert_eq!(transport.request_count(), 3);
        }
    }
}
