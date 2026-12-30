use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use url::Url;

use w_clock_calendar::{
    CalendarCollection, CalendarError, CalendarEvent, CalendarQueryResult, CalendarStore,
    CalendarWeek, Credentials, DavMethod, DiscoveryCompletion, HttpRequest, HttpResponse,
    NaiveDate, ProfileId, Provider, RefreshCompletion, RetryAfter, StoreError, StoredSnapshot,
    Transport, TransportError, Tz, UrlRejection, YandexDiscovery,
};

const ALICE: &str = "alice@example.test";
const BOB: &str = "bob@example.test";
const ALICE_PRINCIPAL: &str = "https://caldav.yandex.ru/principals/alice%40example.test/";
const ALICE_MAIN: &str =
    "https://caldav.yandex.ru/calendars/alice%40example.test/main/";
const ALICE_WORK: &str =
    "https://caldav.yandex.ru/calendars/alice%40example.test/work/";
const ALICE_EXTRA: &str =
    "https://caldav.yandex.ru/calendars/alice%40example.test/extra/";

const T0: SystemTime = UNIX_EPOCH;

struct NoTransport;

impl Transport for NoTransport {
    fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        panic!("the in-memory store must not call a transport by itself")
    }
}

fn store() -> CalendarStore {
    CalendarStore::new(Arc::new(NoTransport))
}

fn creds(email: &str) -> Credentials {
    Credentials::new(email, "application-password").unwrap()
}

fn url(value: &str) -> Url {
    Url::parse(value).unwrap()
}

fn week(year: i32, month: u32, day: u32, zone: &str) -> CalendarWeek {
    CalendarWeek::from_monday(
        NaiveDate::from_ymd_opt(year, month, day).unwrap(),
        zone.parse::<Tz>().unwrap(),
    )
    .unwrap()
}

fn moscow0() -> CalendarWeek {
    week(2026, 12, 28, "Europe/Moscow")
}

fn moscow1() -> CalendarWeek {
    week(2027, 1, 4, "Europe/Moscow")
}

fn now(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn discovery(
    principal: &str,
    home: &str,
    calendars: &[(&str, Option<&str>)],
) -> YandexDiscovery {
    YandexDiscovery {
        principal: url(principal),
        home_set: url(home),
        calendars: calendars
            .iter()
            .map(|(href, name)| CalendarCollection {
                href: url(href),
                display_name: name.map(str::to_owned),
            })
            .collect(),
    }
}

fn alice_discovery() -> YandexDiscovery {
    discovery(
        ALICE_PRINCIPAL,
        "https://caldav.yandex.ru/calendars/",
        &[
            (ALICE_MAIN, Some("SECRET-DISPLAY-MAIN")),
            (ALICE_WORK, Some("SECRET-DISPLAY-WORK")),
        ],
    )
}

fn discovery_hrefs(hrefs: &[&str]) -> YandexDiscovery {
    let items: Vec<(&str, Option<&str>)> = hrefs.iter().map(|href| (*href, None)).collect();
    discovery(
        ALICE_PRINCIPAL,
        "https://caldav.yandex.ru/calendars/",
        &items,
    )
}

fn result(week: &CalendarWeek, titles: &[&str]) -> CalendarQueryResult {
    let start = week.start_utc() + chrono::Duration::hours(9);
    let events = titles
        .iter()
        .enumerate()
        .map(|(index, title)| CalendarEvent {
            uid: format!("uid-{index}"),
            recurrence_id: None,
            title: (*title).to_owned(),
            location: None,
            start,
            end: start + chrono::Duration::hours(1),
            all_day: false,
            start_date: None,
            end_date: None,
            transparent: false,
            tentative: false,
        })
        .collect();
    CalendarQueryResult {
        week: *week,
        events,
    }
}

fn titles(snapshot: &StoredSnapshot) -> Vec<&str> {
    snapshot
        .events()
        .iter()
        .map(|event| event.title.as_str())
        .collect()
}

/// Install a discovery answer through the same opaque ticket path the public
/// API exposes: there is no ticketless install entry point.
fn install(store: &mut CalendarStore, profile: ProfileId, discovery: &YandexDiscovery) {
    let ticket = store.begin_discovery(profile, T0).unwrap();
    let completion = store
        .complete_discovery(ticket, Ok(discovery.clone()), T0)
        .unwrap();
    assert!(matches!(completion, DiscoveryCompletion::Installed { .. }));
}

fn store_with_alice() -> (CalendarStore, ProfileId) {
    let mut store = store();
    let profile = store.login(creds(ALICE));
    install(&mut store, profile, &alice_discovery());
    (store, profile)
}

fn begin(
    store: &mut CalendarStore,
    profile: ProfileId,
    href: &str,
    week: &CalendarWeek,
    at: SystemTime,
) -> w_clock_calendar::RefreshTicket {
    store.begin_refresh(profile, &url(href), week, at).unwrap()
}

fn store_success(
    store: &mut CalendarStore,
    profile: ProfileId,
    href: &str,
    week: &CalendarWeek,
    titles: &[&str],
    at: SystemTime,
) {
    let ticket = begin(store, profile, href, week, at);
    let outcome = store
        .complete(ticket, Ok(result(week, titles)), at)
        .unwrap();
    assert_eq!(
        outcome,
        RefreshCompletion::Stored {
            events: titles.len()
        }
    );
}

#[test]
fn repeated_login_is_one_profile_and_two_profiles_have_independent_keys() {
    let mut store = store();
    let first = store.login(creds(ALICE));
    assert_eq!(store.profiles(), vec![first]);
    // The same login, with different letter case and password, refreshes the
    // same profile rather than adding a duplicate account.
    let again = store.login(Credentials::new("ALICE@example.test", "other-password").unwrap());
    assert_eq!(again, first);
    assert_eq!(store.profiles(), vec![first]);

    let bob = store.login(creds(BOB));
    assert_ne!(bob, first);
    assert_eq!(store.profiles(), vec![first, bob]);

    // Both accounts happen to have the same principal and collection href.
    // Only the profile part of the key keeps them apart.
    let shared = discovery(
        ALICE_PRINCIPAL,
        "https://caldav.yandex.ru/calendars/",
        &[(ALICE_MAIN, Some("Calendar"))],
    );
    install(&mut store, first, &shared);
    install(&mut store, bob, &shared);
    assert_eq!(store.calendars(first).unwrap().len(), 1);
    assert_eq!(store.calendars(bob).unwrap().len(), 1);
    assert_eq!(store.calendars(bob).unwrap()[0].href, url(ALICE_MAIN));

    store.set_selected(first, &url(ALICE_MAIN), true).unwrap();
    store.set_selected(bob, &url(ALICE_MAIN), true).unwrap();
    let w = moscow0();
    store_success(&mut store, first, ALICE_MAIN, &w, &["Alice event"], T0);

    let alice_snapshot = store.snapshot(first, &url(ALICE_MAIN), &w).unwrap();
    assert_eq!(titles(alice_snapshot), vec!["Alice event"]);
    assert_eq!(alice_snapshot.key().profile(), first);
    assert_eq!(alice_snapshot.key().provider(), Provider::Yandex);
    assert!(store.snapshot(bob, &url(ALICE_MAIN), &w).is_none());
    assert!(!store.calendars(bob).unwrap()[0].has_snapshot);

    store_success(&mut store, bob, ALICE_MAIN, &w, &["Bob event"], T0);
    assert_eq!(
        titles(store.snapshot(first, &url(ALICE_MAIN), &w).unwrap()),
        vec!["Alice event"]
    );
    assert_eq!(
        titles(store.snapshot(bob, &url(ALICE_MAIN), &w).unwrap()),
        vec!["Bob event"]
    );
    assert_ne!(
        store.snapshot(first, &url(ALICE_MAIN), &w).unwrap().key().profile(),
        store.snapshot(bob, &url(ALICE_MAIN), &w).unwrap().key().profile()
    );

    // Repeated login does not duplicate the discovered list.
    assert_eq!(store.login(creds(ALICE)), first);
    assert_eq!(store.calendars(first).unwrap().len(), 1);

    // Logging out one profile removes only it and its data.
    assert!(store.logout(first));
    assert!(!store.logout(first));
    assert_eq!(store.profiles(), vec![bob]);
    assert!(store.snapshot(first, &url(ALICE_MAIN), &w).is_none());
    assert_eq!(
        titles(store.snapshot(bob, &url(ALICE_MAIN), &w).unwrap()),
        vec!["Bob event"]
    );
}

#[test]
fn full_discovery_replaces_the_list_and_selection_is_separate_from_visibility() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);

    let list = store.calendars(profile).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].href, main);
    assert_eq!(list[1].href, work);
    // Defaults: not subscribed, but visible as a list entry.
    assert!(list.iter().all(|c| !c.selected && c.visible));

    store.set_selected(profile, &main, true).unwrap();
    store.set_visible(profile, &main, false).unwrap();
    let list = store.calendars(profile).unwrap();
    assert!(list[0].selected);
    assert!(!list[0].visible);
    assert!(!list[1].selected);
    assert!(list[1].visible);

    // Visibility is presentation only: it does not change selection, does
    // not touch the snapshot and does not invalidate an issued ticket.
    let w = moscow0();
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, now(10));
    store.set_visible(profile, &main, true).unwrap();
    assert_eq!(
        store.complete(ticket, Ok(result(&w, &["Visible change kept ticket"])), now(11)),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
    assert!(store.calendars(profile).unwrap()[0].selected);
    assert!(store.calendars(profile).unwrap()[0].visible);
    assert!(store.snapshot(profile, &main, &w).is_some());

    // A hidden collection still owns its snapshot: display is decided by the
    // caller and does not silently unsubscribe the calendar.
    store.set_visible(profile, &main, false).unwrap();
    assert!(store.calendars(profile).unwrap()[0].selected);
    assert!(store.snapshot(profile, &main, &w).is_some());

    // Subscribe to the second calendar, so state on a surviving href must be
    // kept by a full list refresh.
    store.set_selected(profile, &work, true).unwrap();
    store.set_visible(profile, &work, false).unwrap();
    store_success(&mut store, profile, ALICE_WORK, &w, &["Work"], now(20));
    store.set_visible(profile, &main, true).unwrap();
    let removed_main_ticket = begin(&mut store, profile, ALICE_MAIN, &w, now(30));

    // The replacement list is authoritative: main disappears, work survives
    // with its flags/snapshot, a new collection starts with defaults, and a
    // duplicate href in the answer is not duplicated in the list.
    let replacement = discovery(
        ALICE_PRINCIPAL,
        "https://caldav.yandex.ru/calendars/",
        &[
            (ALICE_WORK, Some("Renamed work")),
            (ALICE_WORK, Some("Duplicate ignored")),
            ("https://caldav.yandex.ru/calendars/alice%40example.test/new/", None),
        ],
    );
    install(&mut store, profile, &replacement);
    let list = store.calendars(profile).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].href, work);
    assert_eq!(list[0].display_name.as_deref(), Some("Renamed work"));
    assert!(list[0].selected);
    assert!(!list[0].visible);
    assert!(list[0].has_snapshot);
    assert_eq!(
        list[1].href.as_str(),
        "https://caldav.yandex.ru/calendars/alice%40example.test/new/"
    );
    assert_eq!(list[1].display_name, None);
    assert!(!list[1].selected);
    assert!(list[1].visible);
    assert!(!list[1].has_snapshot);
    assert!(store.snapshot(profile, &main, &w).is_none());
    assert!(store.snapshot(profile, &work, &w).is_some());
    assert_eq!(
        store
            .complete(removed_main_ticket, Ok(result(&w, &["Removed main late"])), now(31))
            .unwrap_err(),
        StoreError::StaleTicket
    );

    // A collection that reappears in a later full list is a new entry: its old
    // selection and snapshot do not come back by accident.
    install(&mut store, profile, &alice_discovery());
    assert!(!store.calendars(profile).unwrap()[0].selected);
    assert!(!store.calendars(profile).unwrap()[0].has_snapshot);
    assert!(store.snapshot(profile, &main, &w).is_none());
}

#[test]
fn snapshot_key_has_provider_profile_principal_href_monday_zone_and_utc_bounds() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    store.set_selected(profile, &main, true).unwrap();
    let w = week(2026, 10, 26, "America/New_York");
    // A DST week, so the bounds are not a 168-hour guess.
    assert_eq!(
        w.end_utc().signed_duration_since(w.start_utc()).num_hours(),
        169
    );
    let fetched = now(1_000_000);
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Keyed event"], fetched);

    let snapshot = store.snapshot(profile, &main, &w).unwrap();
    let key = snapshot.key();
    assert_eq!(key.provider(), Provider::Yandex);
    assert_eq!(key.provider().as_str(), "yandex");
    assert_eq!(key.profile(), profile);
    assert_eq!(key.principal(), &url(ALICE_PRINCIPAL));
    assert_eq!(key.href(), &main);
    assert_eq!(key.week(), &w);
    assert_eq!(key.week().monday(), w.monday());
    assert_eq!(key.week().timezone(), w.timezone());
    assert_eq!(key.week().start_utc(), w.start_utc());
    assert_eq!(key.week().end_utc(), w.end_utc());
    assert_ne!(key.week().start_utc(), key.week().end_utc());
    assert_eq!(snapshot.fetched_at(), fetched);
    assert_eq!(snapshot.age(fetched + Duration::from_secs(90)), Some(Duration::from_secs(90)));
    assert_eq!(snapshot.age(fetched - Duration::from_secs(1)), None);

    // Same Monday and same zone name but another week: no match.
    let other_week = moscow1();
    assert!(store.snapshot(profile, &main, &other_week).is_none());
    // Same Monday date in another zone has different UTC boundaries: no match.
    let same_monday_other_zone = week(2026, 10, 26, "Europe/Moscow");
    assert_eq!(same_monday_other_zone.monday(), w.monday());
    assert_ne!(same_monday_other_zone.timezone(), w.timezone());
    assert_ne!(same_monday_other_zone.start_utc(), w.start_utc());
    assert_ne!(same_monday_other_zone.end_utc(), w.end_utc());
    assert!(store.snapshot(profile, &main, &same_monday_other_zone).is_none());
    // Another href with the same week: no match.
    assert!(store.snapshot(profile, &url(ALICE_WORK), &w).is_none());
    // Another profile with the same principal/href/week: no match.
    let bob = store.login(creds(BOB));
    install(&mut store, bob, &alice_discovery());
    store.set_selected(bob, &main, true).unwrap();
    assert!(store.snapshot(bob, &main, &w).is_none());

    // A changed principal hides the old snapshot (the principal is the key).
    let other_principal = discovery(
        "https://caldav.yandex.ru/principals/other-principal/",
        "https://caldav.yandex.ru/calendars/",
        &[(ALICE_MAIN, Some("Main"))],
    );
    install(&mut store, profile, &other_principal);
    assert!(store.snapshot(profile, &main, &w).is_none());
    let list = store.calendars(profile).unwrap();
    // The href happens to survive, but it belongs to a different owner now:
    // the old selection, visibility, denial and snapshots must not follow it.
    assert!(!list[0].selected);
    assert!(list[0].visible);
    assert!(!list[0].forbidden);
    assert_eq!(list[0].last_error, None);
    assert!(!list[0].has_snapshot);
}

#[test]
fn same_owner_keeps_collection_state_but_a_new_principal_gets_fresh_defaults() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);
    store.set_selected(profile, &main, true).unwrap();
    store.set_selected(profile, &work, true).unwrap();
    store.set_visible(profile, &main, false).unwrap();
    store.set_visible(profile, &work, false).unwrap();
    let w = moscow0();
    let t = now(500);
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Main"], t);
    store_success(&mut store, profile, ALICE_WORK, &w, &["Work"], t);
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(1));
    store
        .complete(ticket, Err(CalendarError::Forbidden), t + Duration::from_secs(2))
        .unwrap();

    // The same principal is the same owner: every per-href flag and snapshot
    // survives a fresh full discovery list.
    install(&mut store, profile, &alice_discovery());
    let list = store.calendars(profile).unwrap();
    assert!(list[0].selected && !list[0].visible && list[0].forbidden);
    assert_eq!(list[0].last_error, Some(CalendarError::Forbidden));
    assert!(!list[0].has_snapshot);
    assert!(list[1].selected && !list[1].visible && !list[1].forbidden);
    assert!(store.snapshot(profile, &work, &w).is_some());

    // A different principal is a different owner even when every href matches.
    // Selection, visibility, denial, error and data all start from defaults.
    let other_principal = discovery(
        "https://caldav.yandex.ru/principals/other-principal/",
        "https://caldav.yandex.ru/calendars/",
        &[(ALICE_MAIN, Some("Main")), (ALICE_WORK, Some("Work"))],
    );
    install(&mut store, profile, &other_principal);
    let list = store.calendars(profile).unwrap();
    assert_eq!(list.len(), 2);
    for calendar in &list {
        assert!(!calendar.selected);
        assert!(calendar.visible);
        assert!(!calendar.forbidden);
        assert_eq!(calendar.last_error, None);
        assert!(!calendar.has_snapshot);
    }
    assert!(store.snapshot(profile, &main, &w).is_none());
    assert!(store.snapshot(profile, &work, &w).is_none());
}

#[test]
fn only_a_full_success_replaces_an_empty_success_clears_and_temporary_errors_keep_the_last_snapshot() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    store.set_selected(profile, &main, true).unwrap();
    let w = moscow0();
    let t = now(100);

    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t);
    assert_eq!(
        store.complete(ticket, Ok(result(&w, &["First"])), t),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
    assert_eq!(titles(store.snapshot(profile, &main, &w).unwrap()), vec!["First"]);

    // An accepted temporary error keeps the previous full snapshot and age.
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(5));
    let error = CalendarError::Transport(TransportError::Timeout);
    let completion = store
        .complete(ticket, Err(error.clone()), t + Duration::from_secs(5))
        .unwrap();
    assert_eq!(completion, RefreshCompletion::Failed { error: error.clone() });
    assert_eq!(completion.error(), Some(&error));
    let snapshot = store.snapshot(profile, &main, &w).unwrap();
    assert_eq!(titles(snapshot), vec!["First"]);
    assert_eq!(snapshot.fetched_at(), t);
    assert_eq!(
        store.calendars(profile).unwrap()[0].last_error,
        Some(error.clone())
    );
    assert!(store.calendars(profile).unwrap()[0].has_snapshot);

    // A success for a different week cannot be applied to the ticket's week.
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(7));
    let wrong_week = result(&moscow1(), &["Wrong week"]);
    assert_eq!(
        store.complete(ticket, Ok(wrong_week), t + Duration::from_secs(7)).unwrap_err(),
        StoreError::WeekMismatch
    );
    assert_eq!(titles(store.snapshot(profile, &main, &w).unwrap()), vec!["First"]);
    assert_eq!(
        store.calendars(profile).unwrap()[0].last_error,
        Some(error.clone())
    );

    // A complete empty success clears the old events and the old error.
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(9));
    assert_eq!(
        store.complete(ticket, Ok(result(&w, &[])), t + Duration::from_secs(9)),
        Ok(RefreshCompletion::Stored { events: 0 })
    );
    let snapshot = store.snapshot(profile, &main, &w).unwrap();
    assert!(snapshot.events().is_empty());
    assert_eq!(snapshot.fetched_at(), t + Duration::from_secs(9));
    assert_eq!(store.calendars(profile).unwrap()[0].last_error, None);

    // A later non-empty success replaces that empty snapshot.
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Second"], t + Duration::from_secs(11));
    assert_eq!(titles(store.snapshot(profile, &main, &w).unwrap()), vec!["Second"]);

    // There is one last snapshot per collection: a success for the next week
    // replaces the previous week's snapshot instead of keeping both.
    let next = moscow1();
    store_success(&mut store, profile, ALICE_MAIN, &next, &["Next week"], t + Duration::from_secs(13));
    assert!(store.snapshot(profile, &main, &w).is_none());
    assert_eq!(titles(store.snapshot(profile, &main, &next).unwrap()), vec!["Next week"]);
}

#[test]
fn unauthorized_hides_the_account_stops_refreshes_and_old_answers_are_stale_after_relogin() {
    let mut store = store();
    let alice = store.login(creds(ALICE));
    let bob = store.login(creds(BOB));
    install(&mut store, alice, &alice_discovery());
    install(&mut store, bob, &alice_discovery());
    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);
    store.set_selected(alice, &main, true).unwrap();
    store.set_selected(alice, &work, true).unwrap();
    store.set_selected(bob, &main, true).unwrap();
    let w = moscow0();
    let t = now(1000);
    store_success(&mut store, alice, ALICE_MAIN, &w, &["Before 401"], t);
    store_success(&mut store, bob, ALICE_MAIN, &w, &["Bob before 401"], t);

    // Two requests are in flight when one gets 401.
    let old_main_ticket = begin(&mut store, alice, ALICE_MAIN, &w, t + Duration::from_secs(1));
    let work_ticket = begin(&mut store, alice, ALICE_WORK, &w, t + Duration::from_secs(1));
    let completion = store
        .complete(work_ticket, Err(CalendarError::Unauthorized), t + Duration::from_secs(2))
        .unwrap();
    assert_eq!(
        completion,
        RefreshCompletion::Failed { error: CalendarError::Unauthorized }
    );
    assert_eq!(store.is_authorized(alice), Ok(false));
    assert_eq!(store.is_authorized(bob), Ok(true));
    assert!(store.snapshot(alice, &main, &w).is_none());
    assert!(store.snapshot(alice, &work, &w).is_none());
    assert_eq!(store.calendars(alice).unwrap_err(), StoreError::Unauthorized);
    assert_eq!(
        store.begin_refresh(alice, &main, &w, t + Duration::from_secs(3)).unwrap_err(),
        StoreError::Unauthorized
    );
    assert_eq!(
        store.client(alice).unwrap_err(),
        StoreError::Unauthorized
    );
    // The other account and its snapshot are untouched.
    assert_eq!(
        titles(store.snapshot(bob, &main, &w).unwrap()),
        vec!["Bob before 401"]
    );
    let bob_ticket = begin(&mut store, bob, ALICE_MAIN, &w, t + Duration::from_secs(3));
    assert!(store.complete(bob_ticket, Ok(result(&w, &["Bob updated"])), t + Duration::from_secs(4)).is_ok());

    // The other in-flight ticket from before the 401 is stale and cannot
    // bring data back while the account is unauthorized.
    assert_eq!(
        store
            .complete(old_main_ticket, Ok(result(&w, &["Late after 401"])), t + Duration::from_secs(4))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert!(store.snapshot(alice, &main, &w).is_none());

    // A new login restores access on the same profile, but the 401 deleted
    // every snapshot of the account: no old data is revealed again.
    let same = store.login(creds(ALICE));
    assert_eq!(same, alice);
    assert_eq!(store.is_authorized(alice), Ok(true));
    assert_eq!(store.profiles(), vec![alice, bob]);
    assert!(store.snapshot(alice, &main, &w).is_none());
    assert!(store.snapshot(alice, &work, &w).is_none());
    assert!(store
        .calendars(alice)
        .unwrap()
        .iter()
        .all(|calendar| !calendar.has_snapshot));

    // Completing the ticket issued before the 401 is still stale after login.
    let old_after_login = {
        let ticket = begin(&mut store, alice, ALICE_MAIN, &w, t + Duration::from_secs(5));
        // A login after issuing the ticket changes the generation again.
        let _ = store.login(creds(ALICE));
        ticket
    };
    assert_eq!(
        store
            .complete(old_after_login, Ok(result(&w, &["Late after relogin"])), t + Duration::from_secs(6))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert!(store.snapshot(alice, &main, &w).is_none());
    assert!(store.snapshot(alice, &work, &w).is_none());

    let ticket = begin(&mut store, alice, ALICE_MAIN, &w, t + Duration::from_secs(7));
    assert_eq!(
        store.complete(ticket, Ok(result(&w, &["Fresh after login"])), t + Duration::from_secs(8)),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
    assert_eq!(
        titles(store.snapshot(alice, &main, &w).unwrap()),
        vec!["Fresh after login"]
    );
}

#[test]
fn forbidden_is_isolated_to_one_collection_and_does_not_stop_the_account() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);
    store.set_selected(profile, &main, true).unwrap();
    store.set_selected(profile, &work, true).unwrap();
    let w = moscow0();
    let t = now(2000);
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Main before"], t);
    store_success(&mut store, profile, ALICE_WORK, &w, &["Work before"], t);

    let main_ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(1));
    let work_ticket = begin(&mut store, profile, ALICE_WORK, &w, t + Duration::from_secs(1));
    let completion = store
        .complete(main_ticket, Err(CalendarError::Forbidden), t + Duration::from_secs(2))
        .unwrap();
    assert_eq!(
        completion,
        RefreshCompletion::Failed { error: CalendarError::Forbidden }
    );

    // Only main is hidden and marked forbidden.
    assert!(store.snapshot(profile, &main, &w).is_none());
    assert_eq!(
        titles(store.snapshot(profile, &work, &w).unwrap()),
        vec!["Work before"]
    );
    assert_eq!(store.is_authorized(profile), Ok(true));
    let list = store.calendars(profile).unwrap();
    assert!(list[0].forbidden);
    assert_eq!(list[0].last_error, Some(CalendarError::Forbidden));
    assert!(!list[1].forbidden);
    assert_eq!(list[1].last_error, None);

    // The work ticket issued before main's 403 remains valid (no generation
    // bump); main's 403 is not an account-level stop.
    assert_eq!(
        store.complete(work_ticket, Ok(result(&w, &["Work updated"])), t + Duration::from_secs(3)),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
    assert_eq!(
        titles(store.snapshot(profile, &work, &w).unwrap()),
        vec!["Work updated"]
    );
    let work_ticket = begin(&mut store, profile, ALICE_WORK, &w, t + Duration::from_secs(4));
    store
        .complete(work_ticket, Ok(result(&w, &["Work again"])), t + Duration::from_secs(5))
        .unwrap();

    // A later full success for main clears its forbidden state and restores it.
    let main_ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(6));
    assert_eq!(
        store.complete(main_ticket, Ok(result(&w, &["Main recovered"])), t + Duration::from_secs(7)),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
    let list = store.calendars(profile).unwrap();
    assert!(!list[0].forbidden);
    assert_eq!(list[0].last_error, None);
    assert_eq!(
        titles(store.snapshot(profile, &main, &w).unwrap()),
        vec!["Main recovered"]
    );
    assert_eq!(
        titles(store.snapshot(profile, &work, &w).unwrap()),
        vec!["Work again"]
    );
}

#[test]
fn retry_after_429_seconds_gates_the_account_without_losing_the_snapshot() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);
    store.set_selected(profile, &main, true).unwrap();
    store.set_selected(profile, &work, true).unwrap();
    let w = moscow0();
    let t = now(3000);
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Keep me"], t);

    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(1));
    let error = CalendarError::RateLimited {
        status: 429,
        retry_after: Some(RetryAfter::Seconds(120)),
    };
    let completion = store
        .complete(ticket, Err(error.clone()), t + Duration::from_secs(1))
        .unwrap();
    assert_eq!(completion, RefreshCompletion::Failed { error: error.clone() });
    assert_eq!(store.retry_until(profile), Some(t + Duration::from_secs(121)));
    assert_eq!(
        titles(store.snapshot(profile, &main, &w).unwrap()),
        vec!["Keep me"]
    );
    assert_eq!(store.calendars(profile).unwrap()[0].last_error, Some(error.clone()));

    // Before the deadline no ticket is issued (for any collection), and the
    // typed Retry-After hint is returned for the UI's own decision.
    let before = t + Duration::from_secs(120);
    let blocked = store
        .begin_refresh(profile, &main, &w, before)
        .unwrap_err();
    assert_eq!(
        blocked,
        StoreError::RateLimited {
            status: 429,
            retry_after: Some(RetryAfter::DateTime(t + Duration::from_secs(121))),
        }
    );
    assert_eq!(
        blocked.retry_after(),
        Some(RetryAfter::DateTime(t + Duration::from_secs(121)))
    );
    assert!(matches!(
        store.begin_refresh(profile, &work, &w, before),
        Err(StoreError::RateLimited { .. })
    ));
    assert_eq!(
        titles(store.snapshot(profile, &main, &w).unwrap()),
        vec!["Keep me"]
    );

    // Re-login refreshes access but does not bypass a server Retry-After.
    let same = store.login(creds(ALICE));
    assert_eq!(same, profile);
    assert_eq!(store.retry_until(profile), Some(t + Duration::from_secs(121)));
    assert_eq!(
        store.begin_refresh(profile, &main, &w, before).unwrap_err(),
        StoreError::RateLimited {
            status: 429,
            retry_after: Some(RetryAfter::DateTime(t + Duration::from_secs(121))),
        }
    );
    assert_eq!(
        titles(store.snapshot(profile, &main, &w).unwrap()),
        vec!["Keep me"]
    );

    // Exactly at the deadline the gate opens and a success replaces the snapshot.
    let at_deadline = t + Duration::from_secs(121);
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, at_deadline);
    assert_eq!(store.retry_until(profile), None);
    assert_eq!(
        store.complete(ticket, Ok(result(&w, &["After retry"])), at_deadline),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
    assert_eq!(
        titles(store.snapshot(profile, &main, &w).unwrap()),
        vec!["After retry"]
    );
}

#[test]
fn retry_after_503_http_date_gates_and_missing_hint_does_not_freeze_the_account() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    store.set_selected(profile, &main, true).unwrap();
    let w = moscow0();
    let deadline = now(1_900_000_000);
    let start = deadline - Duration::from_secs(10);
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Seed"], start);

    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, start);
    let hint = RetryAfter::DateTime(deadline);
    let error = CalendarError::RateLimited {
        status: 503,
        retry_after: Some(hint),
    };
    assert_eq!(
        store.complete(ticket, Err(error.clone()), start),
        Ok(RefreshCompletion::Failed { error })
    );
    assert_eq!(store.retry_until(profile), Some(deadline));
    let blocked = store
        .begin_refresh(profile, &main, &w, deadline - Duration::from_secs(1))
        .unwrap_err();
    assert_eq!(blocked.retry_after(), Some(RetryAfter::DateTime(deadline)));
    assert!(matches!(blocked, StoreError::RateLimited { status: 503, .. }));

    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, deadline);
    assert_eq!(
        store.complete(ticket, Ok(result(&w, &["After date"])), deadline),
        Ok(RefreshCompletion::Stored { events: 1 })
    );

    // A 503 without a Retry-After hint is a typed failure but adds no gate.
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, deadline + Duration::from_secs(1));
    let error = CalendarError::RateLimited { status: 503, retry_after: None };
    assert_eq!(
        store.complete(ticket, Err(error.clone()), deadline + Duration::from_secs(1)),
        Ok(RefreshCompletion::Failed { error })
    );
    assert_eq!(store.retry_until(profile), None);
    assert!(store.begin_refresh(profile, &main, &w, deadline + Duration::from_secs(1)).is_ok());
    assert_eq!(
        titles(store.snapshot(profile, &main, &w).unwrap()),
        vec!["After date"]
    );

    // An absurd seconds value clamps to a future deadline; it must not
    // overflow and silently become an immediate retry.
    let far = deadline + Duration::from_secs(2);
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, far);
    let error = CalendarError::RateLimited {
        status: 429,
        retry_after: Some(RetryAfter::Seconds(u64::MAX)),
    };
    assert!(store.complete(ticket, Err(error), far).is_ok());
    assert!(store.retry_until(profile).is_some());
    assert!(matches!(
        store.begin_refresh(profile, &main, &w, far + Duration::from_secs(1)),
        Err(StoreError::RateLimited { .. })
    ));
}

#[test]
fn a_newer_request_supersedes_older_answers_and_older_errors() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    store.set_selected(profile, &main, true).unwrap();
    let w = moscow0();
    let t = now(4000);
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Seed"], t);

    // Second request overtakes the first, and its success wins.
    let old_ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(1));
    let new_ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(2));
    assert_eq!(
        store.complete(new_ticket, Ok(result(&w, &["New wins"])), t + Duration::from_secs(3)),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
    assert_eq!(
        store
            .complete(old_ticket, Ok(result(&w, &["Old late"])), t + Duration::from_secs(4))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(titles(store.snapshot(profile, &main, &w).unwrap()), vec!["New wins"]);
    assert_eq!(store.calendars(profile).unwrap()[0].last_error, None);

    // An older error is stale as well: it changes neither data nor error.
    let old_ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(5));
    let new_ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(6));
    assert_eq!(
        store.complete(new_ticket, Ok(result(&w, &["Newer success"])), t + Duration::from_secs(7)),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
    assert_eq!(
        store
            .complete(old_ticket, Err(CalendarError::Forbidden), t + Duration::from_secs(8))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(
        titles(store.snapshot(profile, &main, &w).unwrap()),
        vec!["Newer success"]
    );
    let list = store.calendars(profile).unwrap();
    assert!(!list[0].forbidden);
    assert_eq!(list[0].last_error, None);

    // The newer accepted error stays; an older success cannot overwrite it.
    let old_ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(9));
    let new_ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(10));
    assert_eq!(
        store
            .complete(new_ticket, Err(CalendarError::Transport(TransportError::Timeout)), t + Duration::from_secs(11)),
        Ok(RefreshCompletion::Failed { error: CalendarError::Transport(TransportError::Timeout) })
    );
    assert_eq!(
        store
            .complete(old_ticket, Ok(result(&w, &["Older success"])), t + Duration::from_secs(12))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(
        titles(store.snapshot(profile, &main, &w).unwrap()),
        vec!["Newer success"]
    );
    assert_eq!(
        store.calendars(profile).unwrap()[0].last_error,
        Some(CalendarError::Transport(TransportError::Timeout))
    );

    // A stale Retry-After error cannot introduce a retry gate.
    let old_ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(13));
    let new_ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(14));
    store
        .complete(new_ticket, Ok(result(&w, &["No stale gate"])), t + Duration::from_secs(15))
        .unwrap();
    assert_eq!(
        store
            .complete(
                old_ticket,
                Err(CalendarError::RateLimited {
                    status: 429,
                    retry_after: Some(RetryAfter::Seconds(3600)),
                }),
                t + Duration::from_secs(16)
            )
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(store.retry_until(profile), None);
    assert!(store.begin_refresh(profile, &main, &w, t + Duration::from_secs(16)).is_ok());
}

#[test]
fn a_week_switch_a_to_b_to_a_keeps_old_answers_and_errors_out() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    store.set_selected(profile, &main, true).unwrap();
    let a = moscow0();
    let b = moscow1();
    let t = now(5000);
    store_success(&mut store, profile, ALICE_MAIN, &a, &["A seed"], t);

    let a1 = begin(&mut store, profile, ALICE_MAIN, &a, t + Duration::from_secs(1));
    let b1 = begin(&mut store, profile, ALICE_MAIN, &b, t + Duration::from_secs(2));
    let a2 = begin(&mut store, profile, ALICE_MAIN, &a, t + Duration::from_secs(3));

    // The old A request is stale even though the current week is A again.
    assert_eq!(
        store
            .complete(a1, Ok(result(&a, &["A1 late"])), t + Duration::from_secs(4))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(titles(store.snapshot(profile, &main, &a).unwrap()), vec!["A seed"]);
    assert!(store.snapshot(profile, &main, &b).is_none());

    // B was overtaken by the second A request.
    assert_eq!(
        store
            .complete(b1, Ok(result(&b, &["B late"])), t + Duration::from_secs(5))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert!(store.snapshot(profile, &main, &b).is_none());
    assert_eq!(titles(store.snapshot(profile, &main, &a).unwrap()), vec!["A seed"]);

    // Only the latest A request may replace the snapshot.
    assert_eq!(
        store.complete(a2, Ok(result(&a, &["A2 current"])), t + Duration::from_secs(6)),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
    assert_eq!(titles(store.snapshot(profile, &main, &a).unwrap()), vec!["A2 current"]);

    // A late stale error for the old week also changes nothing.
    let b_old = begin(&mut store, profile, ALICE_MAIN, &b, t + Duration::from_secs(7));
    let a_new = begin(&mut store, profile, ALICE_MAIN, &a, t + Duration::from_secs(8));
    assert_eq!(
        store
            .complete(b_old, Err(CalendarError::Forbidden), t + Duration::from_secs(9))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    let list = store.calendars(profile).unwrap();
    assert!(!list[0].forbidden);
    assert_eq!(list[0].last_error, None);
    assert_eq!(
        titles(store.snapshot(profile, &main, &a).unwrap()),
        vec!["A2 current"]
    );
    assert!(store.snapshot(profile, &main, &b).is_none());
    // The newest ticket is still usable.
    assert_eq!(
        store.complete(a_new, Ok(result(&a, &["A newest"])), t + Duration::from_secs(10)),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
}

#[test]
fn changing_selection_or_visibility_has_the_right_generation_effect() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);
    store.set_selected(profile, &main, true).unwrap();
    let w = moscow0();
    let t = now(6000);
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Selected seed"], t);

    // Visibility does not change generation: the ticket survives.
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(1));
    store.set_visible(profile, &main, false).unwrap();
    assert_eq!(
        store.complete(ticket, Ok(result(&w, &["After visibility"])), t + Duration::from_secs(2)),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
    assert_eq!(titles(store.snapshot(profile, &main, &w).unwrap()), vec!["After visibility"]);
    store.set_visible(profile, &main, true).unwrap();

    // Selecting another collection changes the account generation and makes
    // the already issued ticket for main stale.
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(3));
    store.set_selected(profile, &work, true).unwrap();
    assert_eq!(
        store
            .complete(ticket, Ok(result(&w, &["Selection late"])), t + Duration::from_secs(4))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(titles(store.snapshot(profile, &main, &w).unwrap()), vec!["After visibility"]);

    // A -> B -> A in selection state: generation changed twice, so a ticket
    // from the first A state is still stale when A is selected again.
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(5));
    store.set_selected(profile, &main, false).unwrap();
    // An unselected collection cannot issue a ticket.
    assert_eq!(
        store
            .begin_refresh(profile, &main, &w, t + Duration::from_secs(6))
            .unwrap_err(),
        StoreError::NotSelected
    );
    store.set_selected(profile, &work, false).unwrap();
    store.set_selected(profile, &main, true).unwrap();
    assert_eq!(
        store
            .complete(ticket, Ok(result(&w, &["Old selection state"])), t + Duration::from_secs(6))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert!(store.snapshot(profile, &main, &w).is_none());
    assert_eq!(store.calendars(profile).unwrap()[0].last_error, None);

    // Selecting it again works and starts from a fresh generation.
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(8));
    assert_eq!(
        store.complete(ticket, Ok(result(&w, &["Fresh selected"])), t + Duration::from_secs(9)),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
    assert_eq!(titles(store.snapshot(profile, &main, &w).unwrap()), vec!["Fresh selected"]);
    assert_eq!(
        store.begin_refresh(profile, &work, &w, t + Duration::from_secs(10)).unwrap_err(),
        StoreError::NotSelected
    );
}

#[test]
fn login_logout_and_repeat_login_invalidate_old_tickets_even_after_same_week() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    store.set_selected(profile, &main, true).unwrap();
    let w = moscow0();
    let t = now(7000);
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Original"], t);

    // Re-login while logged in keeps the same profile, bumps generation and
    // makes an old ticket stale.
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(1));
    let same = store.login(creds(ALICE));
    assert_eq!(same, profile);
    assert_eq!(
        store
            .complete(ticket, Ok(result(&w, &["After relogin"])), t + Duration::from_secs(2))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(titles(store.snapshot(profile, &main, &w).unwrap()), vec!["Original"]);

    // Logout removes only this profile and all of its in-memory state.
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(3));
    assert!(store.logout(profile));
    assert!(store.snapshot(profile, &main, &w).is_none());

    // A repeated login after logout is a new profile id, not a revived one.
    let fresh = store.login(creds(ALICE));
    assert_ne!(fresh, profile);
    install(&mut store, fresh, &alice_discovery());
    store.set_selected(fresh, &main, true).unwrap();
    store_success(&mut store, fresh, ALICE_MAIN, &w, &["Fresh profile"], t + Duration::from_secs(5));
    assert_eq!(titles(store.snapshot(fresh, &main, &w).unwrap()), vec!["Fresh profile"]);

    // The old ticket from the logged-out profile cannot touch the new one...
    assert_eq!(
        store
            .complete(ticket, Ok(result(&w, &["Old logout ticket"])), t + Duration::from_secs(6))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    // ...and an old error cannot set the new profile's error or retry gate.
    let old_ticket = {
        let ticket = begin(&mut store, fresh, ALICE_MAIN, &w, t + Duration::from_secs(7));
        let _ = store.logout(fresh);
        let fresh2 = store.login(creds(ALICE));
        assert_ne!(fresh2, fresh);
        install(&mut store, fresh2, &alice_discovery());
        store.set_selected(fresh2, &main, true).unwrap();
        (ticket, fresh2)
    };
    assert_eq!(
        store
            .complete(
                old_ticket.0,
                Err(CalendarError::RateLimited {
                    status: 429,
                    retry_after: Some(RetryAfter::Seconds(3600)),
                }),
                t + Duration::from_secs(8)
            )
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(store.retry_until(old_ticket.1), None);
    assert!(store.calendars(old_ticket.1).unwrap().iter().all(|c| c.last_error.is_none()));
}

#[test]
fn tickets_cannot_cross_store_instances() {
    let mut a = store();
    let pa = a.login(creds(ALICE));
    install(&mut a, pa, &alice_discovery());
    a.set_selected(pa, &url(ALICE_MAIN), true).unwrap();
    let w = moscow0();
    let ticket = a.begin_refresh(pa, &url(ALICE_MAIN), &w, now(1)).unwrap();

    let mut b = store();
    let pb = b.login(creds(ALICE));
    install(&mut b, pb, &alice_discovery());
    b.set_selected(pb, &url(ALICE_MAIN), true).unwrap();
    // Same numeric profile slug, generation and serial-equivalent state.
    assert_eq!(pa, pb);
    assert_eq!(
        b.complete(ticket, Ok(result(&w, &["Cross-store"])), now(2)).unwrap_err(),
        StoreError::StaleTicket
    );
    assert!(b.snapshot(pb, &url(ALICE_MAIN), &w).is_none());
    // The ticket's own store also still works (attempt was not consumed by b).
    let ticket2 = a.begin_refresh(pa, &url(ALICE_MAIN), &w, now(3)).unwrap();
    assert!(a.complete(ticket2, Ok(result(&w, &["Own store"])), now(4)).is_ok());
}

#[test]
fn debug_output_reveals_no_account_calendar_or_event_data() {
    const SECRET_USER: &str = "secret.person@example.test";
    const SECRET_PASSWORD: &str = "SUPER-SECRET-PASSWORD";
    const SECRET_PRINCIPAL: &str = "https://caldav.yandex.ru/principals/secret-principal-part/";
    const SECRET_HREF: &str = "https://caldav.yandex.ru/calendars/secret-href-part/";
    const SECRET_DISPLAY: &str = "SECRET-DISPLAY-NAME";
    const SECRET_TITLE: &str = "SECRET-EVENT-TITLE";
    const SECRET_UID: &str = "SECRET-EVENT-UID";
    const SECRET_LOCATION: &str = "SECRET-EVENT-LOCATION";

    let mut store = store();
    let profile = store.login(Credentials::new(SECRET_USER, SECRET_PASSWORD).unwrap());
    let discovered = discovery(SECRET_PRINCIPAL, "https://caldav.yandex.ru/calendars/", &[(SECRET_HREF, Some(SECRET_DISPLAY))]);
    install(&mut store, profile, &discovered);
    store.set_selected(profile, &url(SECRET_HREF), true).unwrap();
    let w = moscow0();
    let start = w.start_utc() + chrono::Duration::hours(9);
    let secret_result = CalendarQueryResult {
        week: w,
        events: vec![CalendarEvent {
            uid: SECRET_UID.to_owned(),
            recurrence_id: None,
            title: SECRET_TITLE.to_owned(),
            location: Some(SECRET_LOCATION.to_owned()),
            start,
            end: start + chrono::Duration::hours(1),
            all_day: false,
            start_date: None,
            end_date: None,
            transparent: false,
            tentative: false,
        }],
    };
    let ticket = begin(&mut store, profile, SECRET_HREF, &w, now(8000));
    let ticket_debug = format!("{ticket:?}");
    let completion = store.complete(ticket, Ok(secret_result), now(8001)).unwrap();
    let snapshot = store.snapshot(profile, &url(SECRET_HREF), &w).unwrap();
    let info = store.calendars(profile).unwrap().remove(0);
    let list_debug = format!("{:?}", store.calendars(profile).unwrap());

    let rendered = [
        format!("{store:?}"),
        format!("{snapshot:?}"),
        format!("{:?}", snapshot.key()),
        format!("{info:?}"),
        list_debug,
        ticket_debug,
        format!("{completion:?}"),
        format!("{profile:?}"),
        format!("{}", StoreError::NotSelected),
    ]
    .join("\n");

    for secret in [
        SECRET_USER,
        SECRET_PASSWORD,
        SECRET_PRINCIPAL,
        SECRET_HREF,
        SECRET_DISPLAY,
        SECRET_TITLE,
        SECRET_UID,
        SECRET_LOCATION,
        "2026-12-28",
        "20261228",
        "Europe/Moscow",
        "Moscow",
    ] {
        assert!(!rendered.contains(secret), "Debug leaked {secret}: {rendered}");
    }
    assert!(rendered.contains("CalendarStore"));
    assert!(rendered.contains("StoredSnapshot"));
    assert!(rendered.contains("RefreshTicket"));
    assert!(rendered.contains("events"));
}

#[test]
fn public_path_discovery_query_ticket_and_snapshot_work_together_with_a_scripted_transport() {
    #[derive(Default)]
    struct Scripted {
        responses: Mutex<VecDeque<HttpResponse>>,
        requests: Mutex<Vec<HttpRequest>>,
    }
    impl Transport for Scripted {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
            self.requests.lock().unwrap().push(request.clone());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(TransportError::Other)
        }
    }

    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:public-snapshot-1\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nSUMMARY:Sync\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let escaped = ics.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let report_body = format!(
        "<d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\"><d:response><d:href>/calendars/main/event.ics</d:href><d:propstat><d:prop><c:calendar-data>{escaped}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"
    );
    let scripted = Arc::new(Scripted::default());
    {
        let mut queue = scripted.responses.lock().unwrap();
        queue.push_back(HttpResponse::new(
            207,
            "<d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal><d:href>/principal/</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>",
        ));
        queue.push_back(HttpResponse::new(
            207,
            "<d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\"><d:response><d:href>/principal/</d:href><d:propstat><d:prop><c:calendar-home-set><d:href>/calendars/</d:href></c:calendar-home-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>",
        ));
        queue.push_back(HttpResponse::new(
            207,
            "<d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\"><d:response><d:href>/calendars/main/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>Main</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>",
        ));
        queue.push_back(HttpResponse::new(207, report_body));
    }

    let mut store = CalendarStore::new(scripted.clone());
    let profile = store.login(creds(ALICE));
    let client = store.client(profile).unwrap();
    let discovered = client.discover().unwrap();
    assert_eq!(discovered.calendars.len(), 1);
    install(&mut store, profile, &discovered);
    let href = discovered.calendars[0].href.clone();
    store.set_selected(profile, &href, true).unwrap();
    let w = week(2026, 12, 28, "Europe/Moscow");
    let ticket = store.begin_refresh(profile, &href, &w, now(9000)).unwrap();
    let answer = client.calendar_query(ticket.href(), ticket.week()).unwrap();
    let completion = store.complete(ticket, Ok(answer), now(9001)).unwrap();
    assert_eq!(completion, RefreshCompletion::Stored { events: 1 });
    let snapshot = store.snapshot(profile, &href, &w).unwrap();
    assert_eq!(titles(snapshot), vec!["Sync"]);
    assert_eq!(snapshot.events()[0].uid, "public-snapshot-1");
    assert_eq!(snapshot.fetched_at(), now(9001));

    let requests = scripted.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests.iter().take(3).all(|r| r.method() == DavMethod::Propfind));
    assert_eq!(requests[3].method(), DavMethod::Report);
    assert!(String::from_utf8_lossy(requests[3].body()).contains("<C:calendar-query"));
}

#[test]
fn unknown_and_invalid_inputs_use_typed_errors_and_do_not_change_state() {
    let mut store = store();
    assert!(store.profiles().is_empty());
    let profile = store.login(creds(ALICE));
    assert!(store.calendars(profile).unwrap().is_empty());
    let w = moscow0();
    assert_eq!(
        store
            .begin_refresh(profile, &url(ALICE_MAIN), &w, now(1))
            .unwrap_err(),
        StoreError::UnknownCollection
    );
    assert_eq!(
        store.set_selected(profile, &url(ALICE_MAIN), true).unwrap_err(),
        StoreError::UnknownCollection
    );
    assert_eq!(
        store.set_visible(profile, &url(ALICE_MAIN), false).unwrap_err(),
        StoreError::UnknownCollection
    );
    let bad_principal = discovery(
        "https://evil.test/principal/",
        "https://caldav.yandex.ru/calendars/",
        &[],
    );
    let ticket = store.begin_discovery(profile, now(1)).unwrap();
    assert_eq!(
        store
            .complete_discovery(ticket, Ok(bad_principal), now(1))
            .unwrap_err(),
        StoreError::InvalidUrl(UrlRejection::Host)
    );
    assert!(store.calendars(profile).unwrap().is_empty());
    let bad_href = discovery(
        ALICE_PRINCIPAL,
        "https://caldav.yandex.ru/calendars/",
        &[("http://caldav.yandex.ru/calendars/x/", None)],
    );
    let ticket = store.begin_discovery(profile, now(1)).unwrap();
    assert_eq!(
        store
            .complete_discovery(ticket, Ok(bad_href), now(1))
            .unwrap_err(),
        StoreError::InvalidUrl(UrlRejection::Scheme)
    );
    assert!(store.calendars(profile).unwrap().is_empty());
    assert!(store.logout(profile));
    assert!(!store.logout(profile));
    assert_eq!(store.calendars(profile).unwrap_err(), StoreError::UnknownProfile);
    assert_eq!(store.is_authorized(profile).unwrap_err(), StoreError::UnknownProfile);
    assert_eq!(
        store
            .begin_refresh(profile, &url(ALICE_MAIN), &w, now(1))
            .unwrap_err(),
        StoreError::UnknownProfile
    );
    assert_eq!(store.client(profile).unwrap_err(), StoreError::UnknownProfile);
    assert!(store.snapshot(profile, &url(ALICE_MAIN), &w).is_none());
    assert_eq!(store.retry_until(profile), None);
}

#[test]
fn explicit_week_change_without_network_invalidates_every_collection_and_discovery_ticket() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);
    store.set_selected(profile, &main, true).unwrap();
    store.set_selected(profile, &work, true).unwrap();
    let a = moscow0();
    let b = moscow1();
    let t = now(10_000);
    store_success(&mut store, profile, ALICE_MAIN, &a, &["Main A"], t);
    store_success(&mut store, profile, ALICE_WORK, &a, &["Work A"], t);

    let main_ticket = begin(&mut store, profile, ALICE_MAIN, &a, t + Duration::from_secs(1));
    let work_ticket = begin(&mut store, profile, ALICE_WORK, &a, t + Duration::from_secs(1));
    let discovery_ticket = store.begin_discovery(profile, t + Duration::from_secs(1)).unwrap();

    // Local, network-free week switch: NoTransport would panic on any send.
    store.set_week(profile, &b).unwrap();
    assert_eq!(store.week(profile), Ok(Some(b)));
    assert_eq!(store.retry_until(profile), None);

    assert_eq!(
        store
            .complete(main_ticket, Ok(result(&a, &["Main late"])), t + Duration::from_secs(2))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(
        store
            .complete(work_ticket, Ok(result(&a, &["Work late"])), t + Duration::from_secs(2))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(
        store
            .complete_discovery(discovery_ticket, Ok(alice_discovery()), t + Duration::from_secs(2))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    // Stored snapshots survive a week switch and stay keyed to their week.
    assert_eq!(titles(store.snapshot(profile, &main, &a).unwrap()), vec!["Main A"]);
    assert_eq!(titles(store.snapshot(profile, &work, &a).unwrap()), vec!["Work A"]);
    assert!(store.snapshot(profile, &main, &b).is_none());

    // Returning to the old week does not revive any old ticket.
    store.set_week(profile, &a).unwrap();
    let returning = begin(&mut store, profile, ALICE_MAIN, &a, t + Duration::from_secs(3));
    store.set_week(profile, &b).unwrap();
    store.set_week(profile, &a).unwrap();
    assert_eq!(
        store
            .complete(returning, Ok(result(&a, &["Revived late"])), t + Duration::from_secs(4))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    store_success(&mut store, profile, ALICE_MAIN, &a, &["Fresh A"], t + Duration::from_secs(5));
    assert_eq!(titles(store.snapshot(profile, &main, &a).unwrap()), vec!["Fresh A"]);
}

#[test]
fn week_change_in_blocked_begin_refresh_still_invalidates_other_collections_old_answers() {
    let mut store = store();
    let profile = store.login(creds(ALICE));
    install(&mut store, profile, &discovery_hrefs(&[ALICE_MAIN, ALICE_WORK, ALICE_EXTRA]));
    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);
    let extra = url(ALICE_EXTRA);
    for href in [&main, &work, &extra] {
        store.set_selected(profile, href, true).unwrap();
    }
    let a = moscow0();
    let b = moscow1();
    let t = now(12_000);
    store_success(&mut store, profile, ALICE_MAIN, &a, &["Main A"], t);
    store_success(&mut store, profile, ALICE_WORK, &a, &["Work A"], t);
    store_success(&mut store, profile, ALICE_EXTRA, &a, &["Extra A"], t);

    let main_ticket = begin(&mut store, profile, ALICE_MAIN, &a, t + Duration::from_secs(1));
    let work_ticket = begin(&mut store, profile, ALICE_WORK, &a, t + Duration::from_secs(1));
    let extra_ticket = begin(&mut store, profile, ALICE_EXTRA, &a, t + Duration::from_secs(1));

    let rate = CalendarError::RateLimited {
        status: 429,
        retry_after: Some(RetryAfter::Seconds(120)),
    };
    assert_eq!(
        store.complete(extra_ticket, Err(rate.clone()), t + Duration::from_secs(2)).unwrap(),
        RefreshCompletion::Failed { error: rate }
    );
    let deadline = t + Duration::from_secs(122);
    assert_eq!(store.retry_until(profile), Some(deadline));

    // The request for the new week is refused by the gate, but the local
    // week change still happens and must invalidate the old answers first.
    let blocked = store.begin_refresh(profile, &main, &b, t + Duration::from_secs(3)).unwrap_err();
    assert_eq!(
        blocked,
        StoreError::RateLimited {
            status: 429,
            retry_after: Some(RetryAfter::DateTime(deadline)),
        }
    );
    assert_eq!(store.week(profile), Ok(Some(b)));
    assert_eq!(store.retry_until(profile), Some(deadline));
    assert_eq!(
        store
            .complete(main_ticket, Ok(result(&a, &["Main late"])), t + Duration::from_secs(4))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(
        store
            .complete(work_ticket, Ok(result(&a, &["Work late"])), t + Duration::from_secs(4))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(titles(store.snapshot(profile, &main, &a).unwrap()), vec!["Main A"]);
    assert!(matches!(
        store.begin_refresh(profile, &work, &b, deadline - Duration::from_secs(1)),
        Err(StoreError::RateLimited { status: 429, .. })
    ));

    // At the deadline the already selected week is used and refresh succeeds.
    let ticket = begin(&mut store, profile, ALICE_MAIN, &b, deadline);
    assert_eq!(
        store.complete(ticket, Ok(result(&b, &["Main B"])), deadline),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
    assert_eq!(titles(store.snapshot(profile, &main, &b).unwrap()), vec!["Main B"]);
}

#[test]
fn parallel_refresh_errors_keep_the_longest_retry_after() {
    const R1: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/r1/";
    const R2: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/r2/";
    const R3: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/r3/";
    const R4: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/r4/";
    let mut store = store();
    let profile = store.login(creds(ALICE));
    install(&mut store, profile, &discovery_hrefs(&[R1, R2, R3, R4]));
    let w = moscow0();
    let t = now(15_000);
    for href in [R1, R2, R3, R4] {
        store.set_selected(profile, &url(href), true).unwrap();
    }
    for href in [R1, R2, R3, R4] {
        store_success(&mut store, profile, href, &w, &["Seed"], t);
    }
    let mut tickets = Vec::new();
    for href in [R1, R2, R3, R4] {
        tickets.push(begin(&mut store, profile, href, &w, t + Duration::from_secs(1)));
    }
    let mut tickets = tickets.into_iter();
    let t1 = tickets.next().unwrap();
    let t2 = tickets.next().unwrap();
    let t3 = tickets.next().unwrap();
    let t4 = tickets.next().unwrap();

    let long = CalendarError::RateLimited {
        status: 429,
        retry_after: Some(RetryAfter::Seconds(120)),
    };
    assert_eq!(
        store.complete(t1, Err(long.clone()), t + Duration::from_secs(2)).unwrap(),
        RefreshCompletion::Failed { error: long }
    );
    let first_deadline = t + Duration::from_secs(122);
    assert_eq!(store.retry_until(profile), Some(first_deadline));

    // A late 503 without a deadline from another calendar must not clear it.
    let no_hint = CalendarError::RateLimited { status: 503, retry_after: None };
    assert_eq!(
        store.complete(t2, Err(no_hint.clone()), t + Duration::from_secs(3)).unwrap(),
        RefreshCompletion::Failed { error: no_hint }
    );
    assert_eq!(store.retry_until(profile), Some(first_deadline));

    // Nor may a shorter deadline from a third calendar shorten it.
    let shorter = CalendarError::RateLimited {
        status: 503,
        retry_after: Some(RetryAfter::Seconds(10)),
    };
    assert_eq!(
        store.complete(t3, Err(shorter.clone()), t + Duration::from_secs(4)).unwrap(),
        RefreshCompletion::Failed { error: shorter }
    );
    assert_eq!(store.retry_until(profile), Some(first_deadline));
    let blocked = store.begin_refresh(profile, &url(R1), &w, t + Duration::from_secs(5)).unwrap_err();
    assert_eq!(
        blocked,
        StoreError::RateLimited {
            status: 429,
            retry_after: Some(RetryAfter::DateTime(first_deadline)),
        }
    );

    // A longer deadline from a fourth calendar replaces the earlier maximum.
    let longer = CalendarError::RateLimited {
        status: 503,
        retry_after: Some(RetryAfter::Seconds(600)),
    };
    assert_eq!(
        store.complete(t4, Err(longer.clone()), t + Duration::from_secs(6)).unwrap(),
        RefreshCompletion::Failed { error: longer }
    );
    let extended = t + Duration::from_secs(606);
    assert_eq!(store.retry_until(profile), Some(extended));
    let blocked = store.begin_refresh(profile, &url(R2), &w, t + Duration::from_secs(7)).unwrap_err();
    assert_eq!(
        blocked,
        StoreError::RateLimited {
            status: 503,
            retry_after: Some(RetryAfter::DateTime(extended)),
        }
    );
    assert_eq!(titles(store.snapshot(profile, &url(R4), &w).unwrap()), vec!["Seed"]);
}

#[test]
fn discovery_retry_after_gates_both_operations_and_late_refresh_errors_cannot_shorten_it() {
    const R1: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/g1/";
    const R2: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/g2/";
    const R3: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/g3/";
    let mut store = store();
    let profile = store.login(creds(ALICE));
    install(&mut store, profile, &discovery_hrefs(&[R1, R2, R3]));
    let w = moscow0();
    let t = now(16_000);
    for href in [R1, R2, R3] {
        store.set_selected(profile, &url(href), true).unwrap();
    }
    store_success(&mut store, profile, R1, &w, &["Seed"], t);
    let t1 = begin(&mut store, profile, R1, &w, t + Duration::from_secs(1));
    let t2 = begin(&mut store, profile, R2, &w, t + Duration::from_secs(1));
    let t3 = begin(&mut store, profile, R3, &w, t + Duration::from_secs(1));
    let discovery_ticket = store.begin_discovery(profile, t + Duration::from_secs(1)).unwrap();

    let rate = CalendarError::RateLimited {
        status: 429,
        retry_after: Some(RetryAfter::Seconds(500)),
    };
    assert_eq!(
        store
            .complete_discovery(discovery_ticket, Err(rate.clone()), t + Duration::from_secs(2))
            .unwrap(),
        DiscoveryCompletion::Failed { error: rate }
    );
    let deadline = t + Duration::from_secs(502);
    assert_eq!(store.retry_until(profile), Some(deadline));

    // The discovery gate is account-wide and blocks both request kinds.
    let expected = StoreError::RateLimited {
        status: 429,
        retry_after: Some(RetryAfter::DateTime(deadline)),
    };
    assert_eq!(store.begin_refresh(profile, &url(R1), &w, t + Duration::from_secs(3)).unwrap_err(), expected.clone());
    assert_eq!(store.begin_discovery(profile, t + Duration::from_secs(3)).unwrap_err(), expected);
    assert_eq!(titles(store.snapshot(profile, &url(R1), &w).unwrap()), vec!["Seed"]);

    // Late parallel refresh errors with a missing or shorter hint leave it.
    let no_hint = CalendarError::RateLimited { status: 503, retry_after: None };
    store.complete(t1, Err(no_hint), t + Duration::from_secs(4)).unwrap();
    assert_eq!(store.retry_until(profile), Some(deadline));
    let shorter = CalendarError::RateLimited {
        status: 503,
        retry_after: Some(RetryAfter::Seconds(60)),
    };
    store.complete(t2, Err(shorter), t + Duration::from_secs(5)).unwrap();
    assert_eq!(store.retry_until(profile), Some(deadline));

    // A longer late refresh error still extends the same shared gate.
    let longer = CalendarError::RateLimited {
        status: 503,
        retry_after: Some(RetryAfter::Seconds(1000)),
    };
    store.complete(t3, Err(longer), t + Duration::from_secs(6)).unwrap();
    let extended = t + Duration::from_secs(1006);
    assert_eq!(store.retry_until(profile), Some(extended));
    assert_eq!(
        store.begin_discovery(profile, t + Duration::from_secs(7)).unwrap_err(),
        StoreError::RateLimited {
            status: 503,
            retry_after: Some(RetryAfter::DateTime(extended)),
        }
    );
}

#[test]
fn discovery_retry_after_shorter_or_missing_never_shortens_an_existing_refresh_gate() {
    let (mut store, profile) = store_with_alice();
    store.set_selected(profile, &url(ALICE_MAIN), true).unwrap();
    let w = moscow0();
    let t = now(17_000);
    let refresh_ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(1));
    let discovery_ticket = store.begin_discovery(profile, t + Duration::from_secs(1)).unwrap();
    let long = CalendarError::RateLimited {
        status: 429,
        retry_after: Some(RetryAfter::Seconds(120)),
    };
    store.complete(refresh_ticket, Err(long), t + Duration::from_secs(2)).unwrap();
    let deadline = t + Duration::from_secs(122);
    let shorter = CalendarError::RateLimited {
        status: 503,
        retry_after: Some(RetryAfter::Seconds(1)),
    };
    assert_eq!(
        store.complete_discovery(discovery_ticket, Err(shorter.clone()), t + Duration::from_secs(3)).unwrap(),
        DiscoveryCompletion::Failed { error: shorter }
    );
    assert_eq!(store.retry_until(profile), Some(deadline));
    assert_eq!(
        store.begin_refresh(profile, &url(ALICE_MAIN), &w, t + Duration::from_secs(4)).unwrap_err(),
        StoreError::RateLimited {
            status: 429,
            retry_after: Some(RetryAfter::DateTime(deadline)),
        }
    );
}

#[test]
fn discovery_error_without_hint_does_not_clear_an_existing_retry_gate() {
    let (mut store, profile) = store_with_alice();
    store.set_selected(profile, &url(ALICE_MAIN), true).unwrap();
    let w = moscow0();
    let t = now(17_500);
    let refresh_ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(1));
    let discovery_ticket = store.begin_discovery(profile, t + Duration::from_secs(1)).unwrap();
    let long = CalendarError::RateLimited {
        status: 503,
        retry_after: Some(RetryAfter::Seconds(120)),
    };
    store.complete(refresh_ticket, Err(long), t + Duration::from_secs(2)).unwrap();
    let deadline = t + Duration::from_secs(122);
    let missing = CalendarError::RateLimited { status: 503, retry_after: None };
    assert_eq!(
        store.complete_discovery(discovery_ticket, Err(missing.clone()), t + Duration::from_secs(3)).unwrap(),
        DiscoveryCompletion::Failed { error: missing }
    );
    assert_eq!(store.retry_until(profile), Some(deadline));
    assert_eq!(
        store.begin_refresh(profile, &url(ALICE_MAIN), &w, t + Duration::from_secs(4)).unwrap_err(),
        StoreError::RateLimited {
            status: 503,
            retry_after: Some(RetryAfter::DateTime(deadline)),
        }
    );
}

#[test]
fn discovery_longer_retry_after_extends_an_existing_refresh_gate() {
    let (mut store, profile) = store_with_alice();
    store.set_selected(profile, &url(ALICE_MAIN), true).unwrap();
    let w = moscow0();
    let t = now(17_800);
    let refresh_ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(1));
    let discovery_ticket = store.begin_discovery(profile, t + Duration::from_secs(1)).unwrap();
    let short = CalendarError::RateLimited {
        status: 429,
        retry_after: Some(RetryAfter::Seconds(60)),
    };
    store.complete(refresh_ticket, Err(short), t + Duration::from_secs(2)).unwrap();
    assert_eq!(store.retry_until(profile), Some(t + Duration::from_secs(62)));
    let longer = CalendarError::RateLimited {
        status: 503,
        retry_after: Some(RetryAfter::Seconds(600)),
    };
    assert_eq!(
        store.complete_discovery(discovery_ticket, Err(longer.clone()), t + Duration::from_secs(3)).unwrap(),
        DiscoveryCompletion::Failed { error: longer }
    );
    let extended = t + Duration::from_secs(603);
    assert_eq!(store.retry_until(profile), Some(extended));
    assert_eq!(
        store.begin_refresh(profile, &url(ALICE_MAIN), &w, t + Duration::from_secs(4)).unwrap_err(),
        StoreError::RateLimited {
            status: 503,
            retry_after: Some(RetryAfter::DateTime(extended)),
        }
    );
}

#[test]
fn discovery_503_without_retry_after_is_a_failure_but_does_not_freeze_the_account() {
    let (mut store, profile) = store_with_alice();
    store.set_selected(profile, &url(ALICE_MAIN), true).unwrap();
    let w = moscow0();
    let t = now(18_000);
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Keep"], t);
    let ticket = store.begin_discovery(profile, t + Duration::from_secs(1)).unwrap();
    let error = CalendarError::RateLimited { status: 503, retry_after: None };
    assert_eq!(
        store.complete_discovery(ticket, Err(error.clone()), t + Duration::from_secs(2)).unwrap(),
        DiscoveryCompletion::Failed { error }
    );
    assert_eq!(store.retry_until(profile), None);
    assert_eq!(titles(store.snapshot(profile, &url(ALICE_MAIN), &w).unwrap()), vec!["Keep"]);
    let ticket = store.begin_discovery(profile, t + Duration::from_secs(3)).unwrap();
    assert_eq!(
        store.complete_discovery(ticket, Ok(alice_discovery()), t + Duration::from_secs(3)).unwrap(),
        DiscoveryCompletion::Installed { calendars: 2 }
    );
}

#[test]
fn discovery_unauthorized_deletes_every_profile_snapshot_and_relogin_does_not_reveal_it() {
    let mut store = store();
    let alice = store.login(creds(ALICE));
    let bob = store.login(creds(BOB));
    install(&mut store, alice, &alice_discovery());
    install(&mut store, bob, &alice_discovery());
    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);
    store.set_selected(alice, &main, true).unwrap();
    store.set_selected(alice, &work, true).unwrap();
    store.set_selected(bob, &main, true).unwrap();
    let w = moscow0();
    let t = now(19_000);
    store_success(&mut store, alice, ALICE_MAIN, &w, &["Alice main"], t);
    store_success(&mut store, alice, ALICE_WORK, &w, &["Alice work"], t);
    store_success(&mut store, bob, ALICE_MAIN, &w, &["Bob main"], t);

    let discovery_ticket = store.begin_discovery(alice, t + Duration::from_secs(1)).unwrap();
    let old_refresh = begin(&mut store, alice, ALICE_MAIN, &w, t + Duration::from_secs(1));
    assert_eq!(
        store
            .complete_discovery(discovery_ticket, Err(CalendarError::Unauthorized), t + Duration::from_secs(2))
            .unwrap(),
        DiscoveryCompletion::Failed { error: CalendarError::Unauthorized }
    );
    assert_eq!(store.is_authorized(alice), Ok(false));
    assert!(store.snapshot(alice, &main, &w).is_none());
    assert!(store.snapshot(alice, &work, &w).is_none());
    assert_eq!(store.calendars(alice).unwrap_err(), StoreError::Unauthorized);
    assert_eq!(store.retry_until(alice), None);
    assert_eq!(titles(store.snapshot(bob, &main, &w).unwrap()), vec!["Bob main"]);

    let same = store.login(creds(ALICE));
    assert_eq!(same, alice);
    assert_eq!(store.is_authorized(alice), Ok(true));
    assert!(store.snapshot(alice, &main, &w).is_none());
    assert!(store.snapshot(alice, &work, &w).is_none());
    assert!(store
        .calendars(alice)
        .unwrap()
        .iter()
        .all(|calendar| !calendar.has_snapshot));
    assert_eq!(
        store
            .complete(old_refresh, Ok(result(&w, &["Old late"])), t + Duration::from_secs(3))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert!(store.snapshot(alice, &main, &w).is_none());

    install(&mut store, alice, &alice_discovery());
    store_success(&mut store, alice, ALICE_MAIN, &w, &["Alice fresh"], t + Duration::from_secs(4));
    assert_eq!(titles(store.snapshot(alice, &main, &w).unwrap()), vec!["Alice fresh"]);
    assert_eq!(titles(store.snapshot(bob, &main, &w).unwrap()), vec!["Bob main"]);
}

#[test]
fn forbidden_deletes_only_its_snapshot_and_login_does_not_clear_or_reveal_it() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);
    store.set_selected(profile, &main, true).unwrap();
    store.set_selected(profile, &work, true).unwrap();
    let w = moscow0();
    let t = now(20_000);
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Main before"], t);
    store_success(&mut store, profile, ALICE_WORK, &w, &["Work before"], t);

    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(1));
    assert_eq!(
        store.complete(ticket, Err(CalendarError::Forbidden), t + Duration::from_secs(2)).unwrap(),
        RefreshCompletion::Failed { error: CalendarError::Forbidden }
    );
    let list = store.calendars(profile).unwrap();
    assert!(list[0].forbidden);
    assert!(!list[0].has_snapshot);
    assert_eq!(list[0].last_error, Some(CalendarError::Forbidden));
    assert!(!list[1].forbidden);
    assert!(list[1].has_snapshot);
    assert_eq!(titles(store.snapshot(profile, &work, &w).unwrap()), vec!["Work before"]);
    assert!(store.snapshot(profile, &main, &w).is_none());

    // Re-login is not proof of access: the collection stays forbidden and its
    // deleted snapshot does not come back. The other collection is untouched.
    assert_eq!(store.login(creds(ALICE)), profile);
    let list = store.calendars(profile).unwrap();
    assert!(list[0].forbidden);
    assert!(!list[0].has_snapshot);
    assert!(!list[1].forbidden);
    assert!(store.snapshot(profile, &main, &w).is_none());
    assert_eq!(titles(store.snapshot(profile, &work, &w).unwrap()), vec!["Work before"]);
    let _ = store.login(creds(ALICE));
    assert!(store.snapshot(profile, &main, &w).is_none());

    // Only a confirmed successful refresh clears the denial and stores fresh data.
    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, t + Duration::from_secs(4));
    assert_eq!(
        store.complete(ticket, Ok(result(&w, &["Main recovered"])), t + Duration::from_secs(5)),
        Ok(RefreshCompletion::Stored { events: 1 })
    );
    let list = store.calendars(profile).unwrap();
    assert!(!list[0].forbidden);
    assert!(list[0].has_snapshot);
    assert_eq!(list[0].last_error, None);
    assert_eq!(titles(store.snapshot(profile, &main, &w).unwrap()), vec!["Main recovered"]);
}

#[test]
fn discovery_ticket_is_bound_to_store_generation_and_latest_discovery_serial() {
    let mut store = store();
    let profile = store.login(creds(ALICE));
    let first = store.begin_discovery(profile, T0).unwrap();
    let second = store.begin_discovery(profile, T0).unwrap();
    assert_eq!(
        store.complete_discovery(first, Ok(alice_discovery()), now(1)).unwrap_err(),
        StoreError::StaleTicket
    );
    assert!(store.calendars(profile).unwrap().is_empty());
    assert_eq!(
        store.complete_discovery(second, Ok(alice_discovery()), now(1)).unwrap(),
        DiscoveryCompletion::Installed { calendars: 2 }
    );
    assert_eq!(store.calendars(profile).unwrap().len(), 2);

    // A later login makes an issued discovery ticket stale.
    let after_login = store.begin_discovery(profile, T0).unwrap();
    assert_eq!(store.login(creds(ALICE)), profile);
    assert_eq!(
        store.complete_discovery(after_login, Ok(alice_discovery()), now(2)).unwrap_err(),
        StoreError::StaleTicket
    );

    // A selection change does too; the list it would install never appears.
    let after_selection = store.begin_discovery(profile, T0).unwrap();
    store.set_selected(profile, &url(ALICE_MAIN), true).unwrap();
    let replacement = discovery(
        ALICE_PRINCIPAL,
        "https://caldav.yandex.ru/calendars/",
        &[(ALICE_WORK, Some("Replacement"))],
    );
    assert_eq!(
        store.complete_discovery(after_selection, Ok(replacement), now(2)).unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(store.calendars(profile).unwrap()[0].href, url(ALICE_MAIN));

    // The newest discovery supersedes an older one; a stale error changes nothing.
    let stale = store.begin_discovery(profile, T0).unwrap();
    let current = store.begin_discovery(profile, T0).unwrap();
    let stale_rate = CalendarError::RateLimited {
        status: 429,
        retry_after: Some(RetryAfter::Seconds(3600)),
    };
    assert_eq!(
        store.complete_discovery(stale, Err(stale_rate), now(3)).unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(store.retry_until(profile), None);
    let list = store.calendars(profile).unwrap();
    assert!(list[0].selected);
    assert!(!list[0].forbidden);
    assert_eq!(list[0].last_error, None);
    let renamed = discovery(
        ALICE_PRINCIPAL,
        "https://caldav.yandex.ru/calendars/",
        &[(ALICE_MAIN, Some("Renamed main"))],
    );
    assert_eq!(
        store.complete_discovery(current, Ok(renamed), now(3)).unwrap(),
        DiscoveryCompletion::Installed { calendars: 1 }
    );
    let list = store.calendars(profile).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].display_name.as_deref(), Some("Renamed main"));
    assert!(list[0].selected);

    // A stale 401 from a superseded discovery cannot hide the account either.
    let stale_unauthorized = store.begin_discovery(profile, T0).unwrap();
    let newest = store.begin_discovery(profile, T0).unwrap();
    assert_eq!(
        store
            .complete_discovery(stale_unauthorized, Err(CalendarError::Unauthorized), now(4))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(store.is_authorized(profile), Ok(true));
    assert_eq!(store.calendars(profile).unwrap().len(), 1);
    let same = discovery(
        ALICE_PRINCIPAL,
        "https://caldav.yandex.ru/calendars/",
        &[(ALICE_MAIN, Some("Renamed main"))],
    );
    assert_eq!(
        store.complete_discovery(newest, Ok(same), now(4)).unwrap(),
        DiscoveryCompletion::Installed { calendars: 1 }
    );

    // Tickets are bound to their store instance; a foreign completion is stale
    // and does not consume the ticket in its own store.
    let mut other = CalendarStore::new(Arc::new(NoTransport));
    let other_profile = other.login(creds(ALICE));
    assert_eq!(other_profile, profile);
    let cross = other.begin_discovery(other_profile, T0).unwrap();
    assert_eq!(
        store.complete_discovery(cross, Ok(alice_discovery()), now(4)).unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(store.calendars(profile).unwrap().len(), 1);
    // The foreign attempt did not consume/disarm the other store's request;
    // its own next ticket is accepted there.
    let own = other.begin_discovery(other_profile, T0).unwrap();
    assert_eq!(
        other.complete_discovery(own, Ok(alice_discovery()), now(4)).unwrap(),
        DiscoveryCompletion::Installed { calendars: 2 }
    );

    let before_logout = store.begin_discovery(profile, T0).unwrap();
    assert!(store.logout(profile));
    assert_eq!(
        store.complete_discovery(before_logout, Ok(alice_discovery()), now(5)).unwrap_err(),
        StoreError::StaleTicket
    );
}

#[test]
fn profile_login_is_the_normalized_stable_account_key() {
    let mut store = store();
    let id = store.login(Credentials::new("ALICE@Example.TEST", "pw").unwrap());
    assert_eq!(store.profile_login(id).unwrap(), ALICE);
    // Re-login with another letter case and password is the same identity.
    let same = store.login(Credentials::new("alice@example.test", "pw2").unwrap());
    assert_eq!(same, id);
    assert_eq!(store.profile_login(same).unwrap(), ALICE);
    let ghost = store.login(creds(BOB));
    assert!(store.logout(ghost));
    assert_eq!(store.profile_login(ghost), Err(StoreError::UnknownProfile));

    // Import assigns fresh ProfileIds: the login is the part that survives.
    let reopened = CalendarStore::import_state(Arc::new(NoTransport), store.export_state()).unwrap();
    let imported = reopened.profiles();
    assert_eq!(imported.len(), 1);
    assert_eq!(reopened.profile_login(imported[0]).unwrap(), ALICE);
}

#[test]
fn clear_snapshots_drops_only_cached_data_and_keeps_access_state() {
    let mut store = store();
    let alice = store.login(creds(ALICE));
    install(&mut store, alice, &alice_discovery());
    let bob = store.login(creds(BOB));
    let bob_discovery = discovery(
        "https://caldav.yandex.ru/principals/bob%40example.test/",
        "https://caldav.yandex.ru/calendars/",
        &[("https://caldav.yandex.ru/calendars/bob%40example.test/main/", None)],
    );
    install(&mut store, bob, &bob_discovery);
    let w = moscow0();
    store.set_selected(alice, &url(ALICE_MAIN), true).unwrap();
    store_success(&mut store, alice, ALICE_MAIN, &w, &["Alice cached"], T0);
    let bob_href = "https://caldav.yandex.ru/calendars/bob%40example.test/main/";
    store.set_selected(bob, &url(bob_href), true).unwrap();
    store_success(&mut store, bob, bob_href, &w, &["Bob cached"], T0);

    // A transient error is recorded next to the surviving snapshot.
    let t = begin(&mut store, alice, ALICE_MAIN, &w, now(1));
    assert_eq!(
        store.complete(t, Err(CalendarError::Transport(TransportError::Timeout)), now(1)).unwrap(),
        RefreshCompletion::Failed { error: CalendarError::Transport(TransportError::Timeout) }
    );
    assert_eq!(store.calendars(alice).unwrap()[0].last_error,
        Some(CalendarError::Transport(TransportError::Timeout)));

    assert_eq!(store.clear_snapshots(alice).unwrap(), 1);
    assert!(store.snapshot(alice, &url(ALICE_MAIN), &w).is_none());
    assert_eq!(store.week(alice).unwrap(), Some(w));
    let list = store.calendars(alice).unwrap();
    assert_eq!(list.len(), 2);
    assert!(list[0].selected);
    assert!(!list[0].has_snapshot);
    assert_eq!(list[0].last_error, Some(CalendarError::Transport(TransportError::Timeout)));
    assert_eq!(store.is_authorized(alice), Ok(true));
    // Only Alice's cache was touched.
    assert_eq!(titles(store.snapshot(bob, &url(bob_href), &w).unwrap()), vec!["Bob cached"]);
    assert_eq!(store.clear_snapshots(alice).unwrap(), 0);

    // A definite denial is not lifted by clearing the already empty cache.
    let denied = begin(&mut store, alice, ALICE_MAIN, &w, now(2));
    assert_eq!(
        store.complete(denied, Err(CalendarError::Forbidden), now(2)).unwrap(),
        RefreshCompletion::Failed { error: CalendarError::Forbidden }
    );
    assert!(store.calendars(alice).unwrap()[0].forbidden);
    assert_eq!(store.clear_snapshots(alice).unwrap(), 0);
    assert!(store.calendars(alice).unwrap()[0].forbidden);
    assert_eq!(store.clear_snapshots(bob).unwrap(), 1);
    let ghost = store.login(creds("carol@example.test"));
    assert!(store.logout(ghost));
    assert_eq!(store.clear_snapshots(ghost), Err(StoreError::UnknownProfile));
}

#[test]
fn a_clone_keeps_store_identity_and_ticket_validity_but_has_separate_state() {
    let (mut store, alice) = store_with_alice();
    let w = moscow0();
    store.set_selected(alice, &url(ALICE_MAIN), true).unwrap();
    let ticket = store.begin_refresh(alice, &url(ALICE_MAIN), &w, T0).unwrap();
    let mut copy = store.clone();
    // The ticket was issued by the original store and is accepted by its
    // exact clone: store identity and access generation were copied.
    assert_eq!(
        copy.complete(ticket, Ok(result(&w, &["staged"])), T0).unwrap(),
        RefreshCompletion::Stored { events: 1 }
    );
    assert_eq!(titles(copy.snapshot(alice, &url(ALICE_MAIN), &w).unwrap()), vec!["staged"]);
    assert!(store.snapshot(alice, &url(ALICE_MAIN), &w).is_none());
    assert_eq!(copy.profile_login(alice).unwrap(), ALICE);

    // The original store was not changed by the clone's completion.
    let ticket = store.begin_refresh(alice, &url(ALICE_MAIN), &w, T0).unwrap();
    assert_eq!(
        store.complete(ticket, Ok(result(&w, &["original"])), T0).unwrap(),
        RefreshCompletion::Stored { events: 1 }
    );
    assert_eq!(titles(store.snapshot(alice, &url(ALICE_MAIN), &w).unwrap()), vec!["original"]);
    assert_eq!(titles(copy.snapshot(alice, &url(ALICE_MAIN), &w).unwrap()), vec!["staged"]);
}

#[test]
fn invalidate_requests_stales_tickets_without_touching_week_selection_or_snapshots() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);
    let w = moscow0();
    store.set_selected(profile, &main, true).unwrap();
    store.set_selected(profile, &work, true).unwrap();
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Main"], T0);

    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, now(2));
    let discovery_ticket = store.begin_discovery(profile, now(2)).unwrap();
    store.invalidate_requests(profile).unwrap();

    // The week, selection and the stored snapshot did not change.
    assert_eq!(store.week(profile), Ok(Some(w)));
    assert_eq!(store.snapshot(profile, &main, &w).map(titles), Some(vec!["Main"]));
    let list = store.calendars(profile).unwrap();
    assert!(list.iter().filter(|c| c.href == main || c.href == work).all(|c| c.selected));
    assert!(store.is_authorized(profile).unwrap());

    // Both an old refresh and an old discovery answer are refused and change nothing.
    assert_eq!(
        store.complete(ticket, Ok(result(&w, &["late"])), now(3)).unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(
        store.complete_discovery(discovery_ticket, Ok(alice_discovery()), now(3)).unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(titles(store.snapshot(profile, &main, &w).unwrap()), vec!["Main"]);

    // A fresh ticket still works after the invalidation.
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Fresh"], now(4));
    assert_eq!(titles(store.snapshot(profile, &main, &w).unwrap()), vec!["Fresh"]);
    let ghost = store.login(creds(BOB));
    assert!(store.logout(ghost));
    assert_eq!(store.invalidate_requests(ghost), Err(StoreError::UnknownProfile));
}

#[test]
fn a_401_keeps_the_collection_list_for_the_view_without_snapshot_or_access() {
    let (mut store, profile) = store_with_alice();
    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);
    let w = moscow0();
    store.set_selected(profile, &main, true).unwrap();
    store.set_selected(profile, &work, true).unwrap();
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Main"], T0);
    store_success(&mut store, profile, ALICE_WORK, &w, &["Work"], T0);

    let ticket = begin(&mut store, profile, ALICE_MAIN, &w, now(1));
    assert_eq!(
        store
            .complete(ticket, Err(CalendarError::Unauthorized), now(1))
            .unwrap(),
        RefreshCompletion::Failed {
            error: CalendarError::Unauthorized
        }
    );
    assert_eq!(store.calendars(profile).unwrap_err(), StoreError::Unauthorized);
    // The view still gets the full list, but no data and no ticket access.
    let list = store.calendars_for_view(profile).unwrap();
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(|info| info.selected && !info.has_snapshot));
    assert_eq!(
        list.iter()
            .find(|info| info.href == main)
            .unwrap()
            .last_error,
        Some(CalendarError::Unauthorized)
    );
    assert!(store.snapshot(profile, &main, &w).is_none());
    assert!(store.snapshot(profile, &work, &w).is_none());
    assert_eq!(
        store.begin_refresh(profile, &main, &w, now(2)).err(),
        Some(StoreError::Unauthorized)
    );
    assert_eq!(
        store.begin_discovery(profile, now(2)).err(),
        Some(StoreError::Unauthorized)
    );

    // A 401 on discovery keeps the same view list and still hides the data.
    let (mut store, profile) = store_with_alice();
    store.set_selected(profile, &main, true).unwrap();
    store_success(&mut store, profile, ALICE_MAIN, &w, &["Main"], T0);
    let discovery = store.begin_discovery(profile, now(1)).unwrap();
    assert_eq!(
        store
            .complete_discovery(discovery, Err(CalendarError::Unauthorized), now(1))
            .unwrap(),
        DiscoveryCompletion::Failed {
            error: CalendarError::Unauthorized
        }
    );
    assert_eq!(store.calendars(profile).unwrap_err(), StoreError::Unauthorized);
    let list = store.calendars_for_view(profile).unwrap();
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(|info| !info.has_snapshot));
    assert!(store.snapshot(profile, &main, &w).is_none());
}
