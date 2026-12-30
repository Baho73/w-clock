use url::Url;

use crate::error::UrlRejection;
use crate::href::{resolve_yandex_href, validate_yandex_url, YANDEX_BASE_URL};

fn url(value: &str) -> Url {
    Url::parse(value).unwrap()
}

#[test]
fn accepts_only_the_fixed_yandex_https_origin() {
    for good in [
        "https://caldav.yandex.ru/",
        "https://caldav.yandex.ru:443/calendars/user%40example.test/",
        "https://CALDAV.YANDEX.RU/principals/users/user%40example.test/",
        "https://caldav.yandex.ru/path%20with%20space/",
    ] {
        assert!(validate_yandex_url(&url(good)).is_ok(), "{good}");
    }

    let cases = [
        ("http://caldav.yandex.ru/", UrlRejection::Scheme),
        ("ftp://caldav.yandex.ru/", UrlRejection::Scheme),
        ("https://evil.test/caldav.yandex.ru/", UrlRejection::Host),
        ("https://caldav.yandex.ru.evil.test/", UrlRejection::Host),
        ("https://caldav.yandex.ru./", UrlRejection::Host),
        ("https://caldav.yandex.ru:8443/", UrlRejection::Port),
        ("https://user:pass@caldav.yandex.ru/", UrlRejection::UserInfo),
        ("https://user@caldav.yandex.ru/", UrlRejection::UserInfo),
        ("https://caldav.yandex.ru/?a=1", UrlRejection::Query),
        ("https://caldav.yandex.ru/#fragment", UrlRejection::Fragment),
    ];
    for (candidate, expected) in cases {
        assert_eq!(
            validate_yandex_url(&url(candidate)),
            Err(expected),
            "{candidate}"
        );
    }
}

#[test]
fn resolves_relative_hrefs_and_keeps_the_same_origin() {
    let base = url(YANDEX_BASE_URL);
    let resolved = resolve_yandex_href(&base, "/principals/users/user%40example.test/", 4096)
        .unwrap();
    assert_eq!(
        resolved.as_str(),
        "https://caldav.yandex.ru/principals/users/user%40example.test/"
    );

    let home = url("https://caldav.yandex.ru/calendars/user%40example.test/");
    assert_eq!(
        resolve_yandex_href(&home, "../other/", 4096).unwrap().as_str(),
        "https://caldav.yandex.ru/calendars/other/"
    );
    assert_eq!(
        resolve_yandex_href(&home, "work/", 4096).unwrap().as_str(),
        "https://caldav.yandex.ru/calendars/user%40example.test/work/"
    );
    assert_eq!(
        resolve_yandex_href(&home, "https://caldav.yandex.ru/calendars/a/", 4096)
            .unwrap()
            .as_str(),
        "https://caldav.yandex.ru/calendars/a/"
    );
}

#[test]
fn rejects_foreign_and_dangerous_hrefs_before_they_become_urls() {
    let base = url(YANDEX_BASE_URL);
    let cases = [
        ("", UrlRejection::Empty),
        ("http://caldav.yandex.ru/x", UrlRejection::Scheme),
        ("ftp://caldav.yandex.ru/x", UrlRejection::Scheme),
        ("https://evil.test/x", UrlRejection::Host),
        ("https://caldav.yandex.ru.evil.test/x", UrlRejection::Host),
        ("https://caldav.yandex.ru:444/x", UrlRejection::Port),
        ("https://user:pass@caldav.yandex.ru/x", UrlRejection::UserInfo),
        ("https://caldav.yandex.ru@evil.test/x", UrlRejection::Host),
        ("//evil.test/x", UrlRejection::Host),
        ("/x?a=1", UrlRejection::Query),
        ("/x#fragment", UrlRejection::Fragment),
    ];
    for (href, expected) in cases {
        assert_eq!(
            resolve_yandex_href(&base, href, 4096),
            Err(expected),
            "{href}"
        );
    }

    let with_backslash = format!("/x{}y", char::from(92u8));
    assert_eq!(
        resolve_yandex_href(&base, &with_backslash, 4096),
        Err(UrlRejection::Backslash)
    );
    let with_control = format!("/x{}y", char::from(1u8));
    assert_eq!(
        resolve_yandex_href(&base, &with_control, 4096),
        Err(UrlRejection::ControlCharacter)
    );
}

#[test]
fn enforces_the_href_length_limit_before_and_after_resolution() {
    let base = url(YANDEX_BASE_URL);
    let too_long = format!("/{}", "a".repeat(60));
    assert_eq!(
        resolve_yandex_href(&base, &too_long, 32),
        Err(UrlRejection::TooLong)
    );
    // The raw href is short, but the absolute result exceeds the same cap.
    assert_eq!(
        resolve_yandex_href(&base, "/a", 25),
        Err(UrlRejection::TooLong)
    );
    assert!(resolve_yandex_href(&base, "/a", 26).is_ok());
}
