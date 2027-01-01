//! Provider identity contract tests: Yandex keys stay as before, Google ids
//! stay opaque/case-sensitive, and a session generation never leaks into keys.

use super::identity::*;
use super::vault::ProfileKey;
use url::Url;

fn yandex_url(path: &str) -> Url {
    Url::parse(&format!("https://caldav.yandex.ru/{path}")).unwrap()
}

fn google_sub(value: &str) -> GoogleSub {
    GoogleSub::new(value).unwrap()
}

fn google_calendar_id(value: &str) -> GoogleCalendarId {
    GoogleCalendarId::new(value).unwrap()
}

fn google_account(sub: &str) -> GoogleAccountKey {
    GoogleAccountKey::new(google_sub(sub))
}

fn google_key(sub: &str, calendar_id: &str) -> GoogleCalendarKey {
    GoogleCalendarKey::new(google_account(sub), google_calendar_id(calendar_id))
}

#[test]
fn yandex_login_key_keeps_its_normalization_and_provider_spelling() {
    let key = ProfileKey::new(" Yandex ", " Alice@Example.Test ");
    assert_eq!(key, ProfileKey::yandex("alice@example.test"));
    assert_eq!(key.provider(), PROVIDER_YANDEX);
    assert_eq!(CalendarProvider::Yandex.as_str(), "yandex");
    assert_eq!(CalendarProvider::Google.as_str(), "google");
}

#[test]
fn google_identifiers_are_opaque_case_sensitive_and_never_trimmed() {
    for value in ["Sub-AbC", " Sub-AbC ", "sub-abc", "1234567890"] {
        assert_eq!(google_sub(value).as_str(), value);
        assert_eq!(google_calendar_id(value).as_str(), value);
        assert_eq!(GoogleClientId::new(value).unwrap().as_str(), value);
        assert_eq!(GoogleEventId::new(value).unwrap().as_str(), value);
    }
    assert_ne!(google_sub("Sub-AbC"), google_sub("sub-abc"));
    assert_ne!(google_calendar_id("Team/Abc"), google_calendar_id("Team/abc"));
    assert_ne!(GoogleClientId::new("Client-A").unwrap(), GoogleClientId::new("client-a").unwrap());
    assert_ne!(GoogleEventId::new("event_A").unwrap(), GoogleEventId::new("event_a").unwrap());
    assert_eq!(GoogleSub::new("").unwrap_err(), IdentityError::Empty);
    assert_eq!(GoogleSub::new(String::new()).unwrap_err(), IdentityError::Empty);
    assert_eq!(GoogleCalendarId::new("").unwrap_err(), IdentityError::Empty);
    assert_eq!(GoogleClientId::new("").unwrap_err(), IdentityError::Empty);
    assert_eq!(GoogleEventId::new("").unwrap_err(), IdentityError::Empty);
}

#[test]
fn google_calendar_key_is_provider_plus_sub_plus_calendar_id() {
    let key = google_key("Sub-A", "Team/Calendar");
    assert_eq!(key.provider(), CalendarProvider::Google);
    assert_eq!(key.account().sub().as_str(), "Sub-A");
    assert_eq!(key.calendar_id().as_str(), "Team/Calendar");
    assert_eq!(
        key.account_key().sub().as_str(),
        "Sub-A",
        "the account key is exactly the verified sub"
    );
    // The same calendarId belongs to a different account, and the same sub
    // has a different calendar per id. Both parts are case-sensitive.
    assert_ne!(key, google_key("Sub-B", "Team/Calendar"));
    assert_ne!(key, google_key("Sub-A", "team/calendar"));
    assert_ne!(key, google_key("sub-a", "Team/Calendar"));
    assert_eq!(key, google_key("Sub-A", "Team/Calendar"));
}

#[test]
fn google_token_binding_uses_client_and_sub_not_the_calendar_key() {
    let client_a = GoogleClientId::new("client-A").unwrap();
    let client_b = GoogleClientId::new("client-B").unwrap();
    let binding = GoogleTokenBinding::new(client_a.clone(), google_sub("Sub-A"));
    assert_eq!(binding.client_id(), &client_a);
    assert_eq!(binding.sub().as_str(), "Sub-A");
    assert_eq!(binding.account_key(), google_account("Sub-A"));
    // Another OAuth client cannot reuse this token, although the calendar
    // account (and therefore its stable calendar keys) stays the same.
    assert_ne!(binding, GoogleTokenBinding::new(client_b, google_sub("Sub-A")));
    let other_sub = GoogleTokenBinding::new(client_a, google_sub("Sub-B"));
    assert_ne!(binding, other_sub);
    assert_ne!(binding.account_key(), other_sub.account_key());
    // Any calendar of the same account is not a token binding: calendarId is
    // deliberately absent from the token key.
    let _ = google_key("Sub-A", "Team/Calendar");
}

#[test]
fn the_same_text_is_a_different_account_in_yandex_and_google() {
    let yandex = CalendarAccountKey::Yandex(ProfileKey::yandex("Same.Id"));
    let google = CalendarAccountKey::Google(google_account("Same.Id"));
    assert_ne!(yandex, google);
    assert_eq!(yandex.provider(), CalendarProvider::Yandex);
    assert_eq!(google.provider(), CalendarProvider::Google);
    assert_eq!(yandex.as_yandex().unwrap().login(), "same.id");
    assert!(yandex.as_google().is_none());
    assert_eq!(google.as_google().unwrap().sub().as_str(), "Same.Id");
    assert!(google.as_yandex().is_none());
}

#[test]
fn yandex_collection_key_keeps_the_existing_url_validation() {
    let account = ProfileKey::yandex("alice@example.test");
    let principal = yandex_url("principals/alice%40example.test/");
    let href = yandex_url("calendars/alice%40example.test/main/");
    let key = YandexCollectionKey::new(account.clone(), principal.clone(), href.clone()).unwrap();
    assert_eq!(key.account, account);
    assert_eq!(key.principal, principal);
    assert_eq!(key.href, href);
    let foreign = Url::parse("https://calendar.google.com/calendar/").unwrap();
    assert_eq!(
        YandexCollectionKey::new(account.clone(), foreign.clone(), href.clone()).unwrap_err(),
        IdentityError::YandexUrl
    );
    assert_eq!(
        YandexCollectionKey::new(account.clone(), principal.clone(), foreign).unwrap_err(),
        IdentityError::YandexUrl
    );
    // A key whose provider is not Yandex is never accepted as a Yandex key.
    let foreign_account = ProfileKey::new("google", "alice@example.test");
    assert_eq!(
        YandexCollectionKey::new(foreign_account, principal, href).unwrap_err(),
        IdentityError::YandexUrl
    );
}

#[test]
fn collection_key_variants_keep_provider_typed_identity() {
    let yandex = CalendarCollectionKey::Yandex(
        YandexCollectionKey::new(
            ProfileKey::yandex("alice@example.test"),
            yandex_url("principals/alice%40example.test/"),
            yandex_url("calendars/alice%40example.test/main/"),
        )
        .unwrap(),
    );
    let google = CalendarCollectionKey::Google(google_key("Sub-A", "Team/Calendar"));
    assert_eq!(yandex.provider(), CalendarProvider::Yandex);
    assert_eq!(google.provider(), CalendarProvider::Google);
    assert_eq!(yandex.account().provider(), CalendarProvider::Yandex);
    assert_eq!(
        google.account(),
        CalendarAccountKey::Google(google_account("Sub-A"))
    );
    assert_ne!(
        google,
        CalendarCollectionKey::Google(google_key("Sub-A", "team/calendar")),
        "calendarId case is part of the stable collection key"
    );
    assert_ne!(
        google,
        CalendarCollectionKey::Google(google_key("Sub-B", "Team/Calendar")),
        "another account's equal calendarId is another key"
    );
}

#[test]
fn session_generation_is_ephemeral_and_rejects_old_commands_after_reconnect() {
    let account = CalendarAccountKey::Google(google_account("Sub-A"));
    let old = CalendarSession::new(account.clone(), SessionGeneration::new(1));
    // Reconnect: same stable account, a new generation. Persisted keys and
    // styles must stay identical, while the old command target is stale.
    let new = CalendarSession::new(account.clone(), SessionGeneration::new(2));
    assert_eq!(old.account, new.account);
    assert_eq!(new.account, CalendarAccountKey::Google(google_account("Sub-A")));
    assert!(!old.is_current(&new));
    assert!(new.is_current(&new));
    assert!(old.is_current(&old));
    // The same numeric generation of another account never matches either.
    let other = CalendarSession::new(
        CalendarAccountKey::Yandex(ProfileKey::yandex("bob@example.test")),
        SessionGeneration::new(2),
    );
    assert!(!other.is_current(&new));
    assert!(!new.is_current(&other));
    assert!(old.is_current(&old));
    assert_eq!(SessionGeneration::new(2).get(), 2);
    assert!(SessionGeneration::new(2) > SessionGeneration::new(1));
}

#[test]
fn yandex_and_google_sessions_with_equal_text_and_generation_stay_apart() {
    let yandex = CalendarSession::new(
        CalendarAccountKey::Yandex(ProfileKey::yandex("same-account")),
        SessionGeneration::new(7),
    );
    let google = CalendarSession::new(
        CalendarAccountKey::Google(google_account("same-account")),
        SessionGeneration::new(7),
    );
    assert_ne!(yandex.account, google.account);
    assert!(!yandex.is_current(&google));
    assert!(!google.is_current(&yandex));
}

#[test]
fn google_identifiers_and_keys_are_redacted_in_debug() {
    let sub = "SECRET-SUB-9";
    let calendar = "SECRET-CALENDAR-9";
    let client = GoogleClientId::new("SECRET-CLIENT-9").unwrap();
    let event = GoogleEventId::new("SECRET-EVENT-9").unwrap();
    let rendered = format!(
        "{:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
        google_sub(sub),
        google_calendar_id(calendar),
        client,
        event,
        google_account(sub),
        google_key(sub, calendar),
        GoogleTokenBinding::new(client.clone(), google_sub(sub)),
        CalendarAccountKey::Google(google_account(sub)),
        CalendarSession::new(
            CalendarAccountKey::Google(google_account(sub)),
            SessionGeneration::new(1),
        ),
    );
    for secret in [sub, calendar, "SECRET-CLIENT-9", "SECRET-EVENT-9"] {
        assert!(!rendered.contains(secret), "Debug leaked {secret}: {rendered}");
    }
    assert!(rendered.contains("<redacted>"));
}

#[test]
fn google_identity_values_round_trip_through_serde_without_normalization() {
    let value = google_key(" Sub-AbC ", "Team/AbC==");
    let text = serde_json::to_string(&value).unwrap();
    let back: GoogleCalendarKey = serde_json::from_str(&text).unwrap();
    assert_eq!(back, value);
    assert_eq!(back.calendar_id().as_str(), "Team/AbC==");
    assert_eq!(back.account().sub().as_str(), " Sub-AbC ");
    let sub: GoogleSub = serde_json::from_str(&serde_json::to_string(&google_sub("AbC")).unwrap()).unwrap();
    assert_eq!(sub.as_str(), "AbC");
}

#[test]
fn typed_style_keys_keep_google_and_yandex_styles_apart() {
    use super::appearance::CalendarStyleView;
    use super::coordinator::CalendarView;
    use std::time::UNIX_EPOCH;

    let google = CalendarCollectionKey::Google(google_key("Sub-A", "Team/Calendar"));
    let style = super::appearance::CalendarStyle::new([1, 2, 3], 8);
    let view = CalendarView {
        version: 1,
        sampled_at: UNIX_EPOCH,
        zone: None,
        appearance: Default::default(),
        styles: vec![CalendarStyleView { key: google.clone(), style }],
        appearance_receipt: None,
        profiles: Vec::new(),
        google_accounts: Vec::new(),
        notice: None,
    };
    assert_eq!(view.style_for_key(&google), style);
    assert_eq!(
        view.style_for_key(&CalendarCollectionKey::Google(google_key("Sub-A", "team/calendar"))),
        super::appearance::CalendarStyle::default()
    );
    assert_eq!(
        view.style_for_key(&CalendarCollectionKey::Google(google_key("Sub-B", "Team/Calendar"))),
        super::appearance::CalendarStyle::default()
    );
}

#[test]
fn yandex_style_record_owner_uses_the_existing_yandex_validation_and_key() {
    use super::appearance::CalendarStyleRecord;

    let record = CalendarStyleRecord {
        provider: "yandex".to_owned(),
        login: "alice@example.test".to_owned(),
        principal: "https://caldav.yandex.ru/principals/alice%40example.test/".to_owned(),
        href: "https://caldav.yandex.ru/calendars/alice%40example.test/main/".to_owned(),
        color: [1, 2, 3],
        thickness: 8,
    };
    let owner = record.owner().unwrap();
    assert_eq!(owner.provider(), CalendarProvider::Yandex);
    assert_eq!(
        owner,
        CalendarCollectionKey::Yandex(
            YandexCollectionKey::new(
                ProfileKey::yandex("alice@example.test"),
                Url::parse(&record.principal).unwrap(),
                Url::parse(&record.href).unwrap(),
            )
            .unwrap()
        )
    );
    // A Google-style record is never accepted by the Yandex-only validator.
    let mut foreign = record.clone();
    foreign.provider = "google".to_owned();
    assert_eq!(foreign.owner(), Err("style provider"));
    let mut bad = record;
    bad.href = "https://calendar.google.com/calendar/".to_owned();
    assert_eq!(bad.owner(), Err("style href"));
}

#[test]
fn collection_target_rejects_a_stale_draft_and_a_foreign_account() {
    let account = CalendarAccountKey::Google(google_account("Sub-A"));
    let collection = CalendarCollectionKey::Google(google_key("Sub-A", "Team/Calendar"));
    let old = CalendarSession::new(account.clone(), SessionGeneration::new(1));
    let current = CalendarSession::new(account.clone(), SessionGeneration::new(2));
    let target = CalendarCollectionTarget::new(old.clone(), collection.clone()).unwrap();
    // Draft/command saved before the reconnect: same stable collection key,
    // older live generation -> stale.
    assert!(!target.is_current(&current));
    let fresh = CalendarCollectionTarget::new(current.clone(), collection.clone()).unwrap();
    assert!(fresh.is_current(&current));
    assert!(!fresh.is_current(&old));
    // A collection whose account does not match the session is not addressable.
    let foreign = CalendarCollectionKey::Google(google_key("Sub-B", "Team/Calendar"));
    assert!(CalendarCollectionTarget::new(current.clone(), foreign).is_none());
    let yandex_session = CalendarSession::new(
        CalendarAccountKey::Yandex(ProfileKey::yandex("same-account")),
        SessionGeneration::new(2),
    );
    assert!(!fresh.is_current(&yandex_session));
}