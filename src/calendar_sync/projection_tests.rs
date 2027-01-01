//! T-006 projection tests: entirely local fixtures, a scripted no-op transport
//! and synthetic verified zones. No network, accounts, files or UI.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, NaiveDate, Offset, TimeDelta, TimeZone, Utc};
use chrono_tz::Tz;
use url::Url;
use w_clock::schedule::Date as ScheduleDate;
use w_clock_calendar::{
    parse_calendar_data, CalendarEvent, CalendarStore, Credentials, HttpRequest, HttpResponse,
    ProfileId, RecurrenceId, Transport, TransportError,
};

use super::coordinator::{
    CalendarView, CollectionStatus, CollectionView, ProfileView, SnapshotView,
};
use super::projection::*;
use super::vault::ProfileKey;
use super::zone::{
    CalendarZone, CalendarZoneCache, WindowsTimeZoneProbe, WindowsZoneKey, ZoneUnavailable,
};

// ---- local-only helpers -----------------------------------------------

struct NoTransport;

impl Transport for NoTransport {
    fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        panic!("projection tests must not perform network I/O")
    }
}

fn ids(logins: &[&str]) -> Vec<ProfileId> {
    let mut store = CalendarStore::new(Arc::new(NoTransport));
    logins
        .iter()
        .map(|login| {
            let credentials = Credentials::new(*login, "local-fixture-password").unwrap();
            store.login(credentials)
        })
        .collect()
}

struct TzProbe {
    tz: Tz,
    windows: &'static str,
}

impl WindowsTimeZoneProbe for TzProbe {
    fn key(&self) -> Result<WindowsZoneKey, ZoneUnavailable> {
        Ok(WindowsZoneKey::new(self.windows, false))
    }

    fn offset_minutes_at(&self, utc_minute: i64) -> Option<i32> {
        let instant = Utc.timestamp_opt(utc_minute.checked_mul(60)?, 0).single()?;
        let seconds = self
            .tz
            .offset_from_utc_datetime(&instant.naive_utc())
            .fix()
            .local_minus_utc();
        assert_eq!(seconds % 60, 0, "fixture zones use whole-minute offsets");
        i32::try_from(seconds / 60).ok()
    }
}

fn verified_zone(
    year: u16,
    month: u8,
    day: u8,
    iana: &str,
    windows: &'static str,
) -> CalendarZone {
    let tz: Tz = iana.parse().expect("IANA zone exists in chrono-tz");
    let monday = ScheduleDate::new(year, month, day).expect("valid fixture Monday");
    CalendarZoneCache::new()
        .update(&TzProbe { tz, windows }, monday)
        .expect("synthetic Windows/IANA agreement makes a confirmed zone")
}

fn ny_spring() -> CalendarZone {
    verified_zone(2026, 3, 2, "America/New_York", "Eastern Standard Time")
}

fn ny_fall() -> CalendarZone {
    verified_zone(2026, 10, 26, "America/New_York", "Eastern Standard Time")
}

fn moscow_week() -> CalendarZone {
    verified_zone(2026, 12, 28, "Europe/Moscow", "Russian Standard Time")
}

fn href(name: &str) -> Url {
    Url::parse(&format!(
        "https://caldav.yandex.ru/calendars/fixture/{name}/"
    ))
    .expect("valid fixture collection URL")
}

fn utc(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, second)
        .single()
        .expect("valid UTC fixture")
}

fn naive(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("valid fixture date")
}

fn timed(
    uid: &str,
    title: &str,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> CalendarEvent {
    CalendarEvent {
        uid: uid.to_owned(),
        recurrence_id: None,
        title: title.to_owned(),
        location: None,
        start,
        end,
        all_day: false,
        start_date: None,
        end_date: None,
        transparent: false,
        tentative: false,
    }
}

fn all_day(
    uid: &str,
    title: &str,
    start_date: NaiveDate,
    end_date: NaiveDate,
) -> CalendarEvent {
    // Deliberately unrelated UTC endpoints: DATE projection must use the
    // calendar dates and must not shift them through UTC.
    CalendarEvent {
        uid: uid.to_owned(),
        recurrence_id: None,
        title: title.to_owned(),
        location: None,
        start: DateTime::<Utc>::from_timestamp(0, 0).unwrap(),
        end: DateTime::<Utc>::from_timestamp(1, 0).unwrap(),
        all_day: true,
        start_date: Some(start_date),
        end_date: Some(end_date),
        transparent: false,
        tentative: false,
    }
}

fn snapshot(events: Vec<CalendarEvent>) -> SnapshotView {
    SnapshotView { fetched_at: UNIX_EPOCH, events: events.into() }
}

fn visible_collection(href: Url, events: Vec<CalendarEvent>) -> CollectionView {
    CollectionView {
        href,
        display_name: Some("fixture calendar".to_owned()),
        selected: true,
        visible: true,
        forbidden: false,
        status: CollectionStatus::Ready,
        last_attempt_at: None,
        last_success_at: None,
        last_success_age: None,
        error: None,
        next_attempt_at: None,
        snapshot: Some(snapshot(events)),
    }
}

fn profile(id: ProfileId, login: &str, collections: Vec<CollectionView>) -> ProfileView {
    ProfileView {
        key: ProfileKey::yandex(login),
        profile: Some(id),
        principal: None,
        paused: false,
        interval_minutes: 5,
        deleting: false,
        authorized: true,
        recovering: false,
        in_flight: false,
        next_refresh_at: None,
        retry_after_until: None,
        last_attempt_at: None,
        last_error: None,
        storage_error: None,
        collections,
    }
}

fn view(zone: CalendarZone, profiles: Vec<ProfileView>) -> CalendarView {
    CalendarView {
        version: 41,
        sampled_at: SystemTime::UNIX_EPOCH,
        zone: Some(zone),
        appearance: super::appearance::CalendarAppearance::default(),
        styles: Vec::new(),
        appearance_receipt: None,
        profiles,
        google_accounts: Vec::new(),
        notice: None,
    }
}

fn plain_style(_profile: &ProfileView, _collection: &CollectionView) -> CalendarRingStyle {
    CalendarRingStyle::new([12, 34, 56], 3)
}

fn vcalendar(body: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//W-Clock projection fixture//EN\r\n{body}END:VCALENDAR\r\n"
    )
}

fn titles<'a>(hits: &[CalendarHit<'a>]) -> Vec<&'a str> {
    hits.iter().map(|hit| hit.instance.event.title.as_str()).collect()
}

fn previous_representable(angle: f32) -> f32 {
    if angle == 0.0 {
        -f32::from_bits(1)
    } else {
        assert!(angle > 0.0, "canonical dial angles are non-negative");
        f32::from_bits(angle.to_bits() - 1)
    }
}

fn single_view(zone: CalendarZone, login: &str, collections: Vec<CollectionView>) -> CalendarView {
    let id = ids(&[login]).remove(0);
    view(zone, vec![profile(id, login, collections)])
}

// ---- admission and versioning -----------------------------------------

#[test]
fn only_selected_visible_authorized_nonempty_snapshots_are_projected() {
    let zone = ny_fall();
    let people = ids(&[
        "alice@example.test",
        "unauthorized@example.test",
        "deleting@example.test",
        "no-id@example.test",
    ]);
    let good = timed(
        "eligible",
        "Eligible",
        utc(2026, 10, 26, 14, 0, 0),
        utc(2026, 10, 26, 15, 0, 0),
    );
    let good_href = href("good");
    let mut unselected = visible_collection(href("unselected"), vec![good.clone()]);
    unselected.selected = false;
    let mut invisible = visible_collection(href("invisible"), vec![good.clone()]);
    invisible.visible = false;
    let mut forbidden = visible_collection(href("forbidden"), vec![good.clone()]);
    forbidden.forbidden = true;
    forbidden.status = CollectionStatus::Forbidden;
    let mut refused_status = visible_collection(href("refused-status"), vec![good.clone()]);
    refused_status.status = CollectionStatus::Forbidden;
    let mut unauthorized_status =
        visible_collection(href("unauthorized-status"), vec![good.clone()]);
    unauthorized_status.status = CollectionStatus::Unauthorized;
    let empty = visible_collection(href("empty"), Vec::new());
    let mut no_snapshot = visible_collection(href("no-snapshot"), vec![good.clone()]);
    no_snapshot.snapshot = None;
    let outside = visible_collection(
        href("outside"),
        vec![timed(
            "outside",
            "Outside",
            utc(2026, 11, 10, 14, 0, 0),
            utc(2026, 11, 10, 15, 0, 0),
        )],
    );
    let alice = profile(
        people[0],
        "alice@example.test",
        vec![
            visible_collection(good_href.clone(), vec![good.clone()]),
            unselected,
            invisible,
            forbidden,
            refused_status,
            unauthorized_status,
            empty,
            no_snapshot,
            outside,
        ],
    );
    let mut unauthorized = profile(
        people[1],
        "unauthorized@example.test",
        vec![visible_collection(href("unauthorized"), vec![good.clone()])],
    );
    unauthorized.authorized = false;
    let mut deleting = profile(
        people[2],
        "deleting@example.test",
        vec![visible_collection(href("deleting"), vec![good.clone()])],
    );
    deleting.deleting = true;
    let mut no_id = profile(
        people[3],
        "no-id@example.test",
        vec![visible_collection(href("no-id"), vec![good])],
    );
    no_id.profile = None;
    // A profile without an id can only be a malformed caller fixture; the
    // view helper's own predicate would still admit it, so the projection
    // must refuse it explicitly.
    no_id.authorized = true;

    let fixture = view(zone, vec![alice, unauthorized, deleting, no_id]);
    let projected = project_view(&fixture, 0, plain_style).expect("valid admission fixture");
    assert_eq!(projected.layers.len(), 1);
    assert_eq!(projected.layers[0].id.yandex_calendar(), Some(&good_href));
    assert_eq!(projected.layers[0].ring.active_ranges.len(), 1);
    assert_eq!(projected.instances.len(), 1);
    assert_eq!(projected.instances[0].event.title, "Eligible");
    assert_eq!(projected.view_version, fixture.version);
    assert_eq!(
        projected.zone_version,
        fixture.zone.as_ref().expect("zone").version()
    );
    assert_eq!(projected.index.layers.len(), 1);
}

#[test]
fn local_layer_count_offsets_layers_instances_and_index_and_matches_paper_indices() {
    let zone = ny_fall();
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![
            visible_collection(
                href("one"),
                vec![timed(
                    "one",
                    "One",
                    utc(2026, 10, 26, 13, 0, 0),
                    utc(2026, 10, 26, 14, 0, 0),
                )],
            ),
            visible_collection(
                href("two"),
                vec![timed(
                    "two",
                    "Two",
                    utc(2026, 10, 26, 14, 0, 0),
                    utc(2026, 10, 26, 15, 0, 0),
                )],
            ),
        ],
    );
    let projected = project(
        &fixture,
        fixture.zone.as_ref().unwrap(),
        5,
        plain_style,
    )
    .expect("projection with local layer offset");
    assert_eq!(projected.local_layer_count, 5);
    assert_eq!(projected.layers.len(), 2);
    assert_eq!(projected.layers[0].layer_index, 5);
    assert_eq!(projected.layers[1].layer_index, 6);
    assert_eq!(projected.instances[0].layer_index, 5);
    assert_eq!(projected.instances[1].layer_index, 6);
    assert_eq!(projected.layers[0].instances, 0..1);
    assert_eq!(projected.layers[1].instances, 1..2);
    assert_eq!(projected.index.spans_for_layer(0), &[]);
    assert!(!projected.index.spans_for_layer(5).is_empty());
    assert_eq!(projected.index.spans_for_layer(6).len(), 1);

    // Monday 09:00 and 10:00 local in the still-EDT week.
    let one = 9 * 3600;
    let two = 10 * 3600;
    assert_eq!(titles(&projected.hits(5, one)), vec!["One"]);
    assert_eq!(titles(&projected.hits(6, two)), vec!["Two"]);
    assert!(projected.hits(0, one).is_empty());
    assert!(projected.hits(5, two).is_empty());
    assert_eq!(
        titles(&projected.hits_at_angle(
            5,
            angle_deg_at_dial_second(one).expect("in-week angle")
        )),
        vec!["One"]
    );
}

#[test]
fn angle_and_dial_second_helpers_use_the_same_seven_by_24_dial() {
    assert_eq!(dial_second_at_angle(0.0), Some(0));
    assert_eq!(dial_second_at_angle(360.0), Some(0));
    assert_eq!(dial_second_at_angle(-90.0), Some(453_600));
    assert_eq!(dial_second_at_angle(f32::NAN), None);
    assert_eq!(dial_second_at_angle(f32::INFINITY), None);
    assert_eq!(angle_deg_at_dial_second(0), Some(0.0));
    assert_eq!(angle_deg_at_dial_second(302_400), Some(180.0));
    assert_eq!(angle_deg_at_dial_second(DIAL_SECONDS_PER_WEEK), None);
    let one = angle_deg_at_dial_second(1).unwrap();
    assert_eq!(dial_second_at_angle(one), Some(1));
    assert_eq!(DIAL_SECONDS_PER_WEEK, 7 * 24 * 60 * 60);
    assert_eq!(u32::from(DIAL_MINUTES_PER_WEEK) * 60, DIAL_SECONDS_PER_WEEK);
}

#[test]
fn every_dial_second_boundary_roundtrips_and_previous_f32_is_previous_second() {
    let mut non_exact_boundaries = 0usize;
    for second in 0..DIAL_SECONDS_PER_WEEK {
        let start = angle_deg_at_dial_second(second).expect("in-week second");
        assert_eq!(
            dial_second_at_angle(start),
            Some(second),
            "canonical start must round-trip for second {second}"
        );
        let scaled = f64::from(start) * 1680.0;
        assert!(
            scaled >= f64::from(second),
            "canonical start must reach the exact boundary for second {second}"
        );
        if scaled > f64::from(second) {
            non_exact_boundaries += 1;
        }
        let before = previous_representable(start);
        let expected_previous = if second == 0 {
            DIAL_SECONDS_PER_WEEK - 1
        } else {
            second - 1
        };
        assert_eq!(
            dial_second_at_angle(before),
            Some(expected_previous),
            "the previous representable angle must stay before second {second}"
        );
        assert!(
            f64::from(before) * 1680.0 < f64::from(second),
            "canonical start must be the minimal f32 reaching second {second}"
        );
    }
    // Only boundaries whose reduced denominator is a power of two are exact
    // f32 values: 105 | second. The rest (599040 boundaries) need ceil-f32.
    assert_eq!(non_exact_boundaries, DIAL_SECONDS_PER_WEEK as usize - 5760);
}

#[test]
fn hits_at_angle_uses_canonical_f32_boundaries_at_both_event_ends() {
    let zone = moscow_week();
    let week_start = zone.calendar_week().start_utc().timestamp();
    let at = |seconds: i64| -> DateTime<Utc> {
        Utc.timestamp_opt(week_start + seconds, 0).single().unwrap()
    };
    // The exact boundaries 540/1680 and 1800/1680 are not f32 values.
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(
            href("angle-boundaries"),
            vec![timed(
                "angle-boundaries",
                "Boundaries",
                at(540),
                at(1800),
            )],
        )],
    );
    let projected = project_view(&fixture, 0, plain_style).expect("boundary fixture");
    let start = angle_deg_at_dial_second(540).unwrap();
    let end = angle_deg_at_dial_second(1800).unwrap();
    assert!(f64::from(start) * 1680.0 > 540.0, "start is not exactly representable");
    assert!(f64::from(end) * 1680.0 > 1800.0, "end is not exactly representable");
    assert_eq!(dial_second_at_angle(start), Some(540));
    assert_eq!(dial_second_at_angle(end), Some(1800));
    assert_eq!(dial_second_at_angle(previous_representable(start)), Some(539));
    assert_eq!(dial_second_at_angle(previous_representable(end)), Some(1799));

    assert_eq!(titles(&projected.hits_at_angle(0, start)), vec!["Boundaries"]);
    assert!(projected
        .hits_at_angle(0, previous_representable(start))
        .is_empty());
    assert!(projected.hits_at_angle(0, end).is_empty());
    assert_eq!(
        titles(&projected.hits_at_angle(0, previous_representable(end))),
        vec!["Boundaries"]
    );
    assert_eq!(
        projected.instances[0].spans,
        vec![CalendarDialSpan {
            start_second: 540,
            end_second: 1800,
            offset_seconds: Some(3 * 3600),
        }]
    );
}

#[test]
fn style_parameters_are_input_and_errors_are_safe() {
    let zone = ny_fall();
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(
            href("good"),
            vec![timed(
                "one",
                "One",
                utc(2026, 10, 26, 13, 0, 0),
                utc(2026, 10, 26, 14, 0, 0),
            )],
        )],
    );
    let colored = project_view(&fixture, 0, |_, _| CalendarRingStyle::new([9, 8, 7], 8))
        .expect("valid style parameters");
    assert_eq!(colored.layers[0].ring.color, [9, 8, 7]);
    assert_eq!(colored.layers[0].ring.thickness, 8);
    assert_eq!(
        project_view(&fixture, 0, |_, _| CalendarRingStyle::new([1, 2, 3], 0)).unwrap_err(),
        CalendarProjectionError::InvalidThickness { layer_index: 0, thickness: 0 }
    );
    assert_eq!(
        project_view(&fixture, 0, |_, _| CalendarRingStyle::new([1, 2, 3], 17)).unwrap_err(),
        CalendarProjectionError::InvalidThickness { layer_index: 0, thickness: 17 }
    );
    assert_eq!(
        project_view(&fixture, 0, |_, _| CalendarRingStyle::new([1, 2, 3], 16))
            .expect("16 is valid")
            .layers[0]
            .ring
            .thickness,
        16
    );
    let mut no_zone = fixture.clone();
    no_zone.zone = None;
    assert_eq!(
        project_view(&no_zone, 0, plain_style).unwrap_err(),
        CalendarProjectionError::MissingZone
    );
    let other_zone = verified_zone(
        2026,
        3,
        2,
        "America/New_York",
        "Eastern Standard Time",
    );
    assert_eq!(
        project(&fixture, &other_zone, 0, plain_style).unwrap_err(),
        CalendarProjectionError::ZoneMismatch
    );
}

// ---- week boundaries and second precision -----------------------------

#[test]
fn week_edges_clip_half_open_and_seconds_are_the_hit_unit() {
    let zone = moscow_week();
    let week_start = zone.calendar_week().start_utc().timestamp();
    let at = |seconds: i64| -> DateTime<Utc> {
        Utc.timestamp_opt(week_start + seconds, 0).single().unwrap()
    };
    let week = i64::from(DIAL_SECONDS_PER_WEEK);
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(
            href("edges"),
            vec![
                timed("ends-at-start", "Ends at start", at(-1800), at(0)),
                timed("crosses-start", "Crosses start", at(-1800), at(1800)),
                timed("zero", "Zero", at(1000), at(1000)),
                timed("inside", "Inside", at(3600), at(7200)),
                timed("ends-at-end", "Ends at end", at(week - 60), at(week)),
                timed("crosses-end", "Crosses end", at(week - 300), at(week + 600)),
                timed("starts-at-end", "Starts at end", at(week), at(week + 600)),
            ],
        )],
    );
    let projected = project_view(&fixture, 0, plain_style).expect("edge fixture");
    let mut instance_titles: Vec<&str> = projected
        .instances
        .iter()
        .map(|instance| instance.event.title.as_str())
        .collect();
    instance_titles.sort_unstable();
    assert_eq!(
        instance_titles,
        vec!["Crosses end", "Crosses start", "Ends at end", "Inside"]
    );
    assert_eq!(titles(&projected.hits(0, 0)), vec!["Crosses start"]);
    assert_eq!(titles(&projected.hits(0, 1799)), vec!["Crosses start"]);
    assert!(projected.hits(0, 1800).is_empty());
    assert!(projected.hits(0, 3599).is_empty());
    assert_eq!(titles(&projected.hits(0, 3600)), vec!["Inside"]);
    assert_eq!(titles(&projected.hits(0, 7199)), vec!["Inside"]);
    assert!(projected.hits(0, 7200).is_empty());
    assert_eq!(titles(&projected.hits(0, 604_739)), vec!["Crosses end"]);
    assert_eq!(
        titles(&projected.hits(0, 604_740)),
        vec!["Crosses end", "Ends at end"]
    );
    assert_eq!(
        titles(&projected.hits(0, 604_799)),
        vec!["Crosses end", "Ends at end"]
    );
    assert!(projected.hits(0, 604_800).is_empty());
    for instance in &projected.instances {
        assert!(!instance.spans.is_empty());
        for span in &instance.spans {
            assert!(span.start_second < span.end_second);
            assert!(span.end_second <= DIAL_SECONDS_PER_WEEK);
        }
    }
}

#[test]
fn subsecond_event_edges_are_normalised_to_covering_whole_seconds() {
    let zone = moscow_week();
    let week_start = zone.calendar_week().start_utc().timestamp();
    let start = Utc.timestamp_opt(week_start + 10, 0).single().unwrap()
        + TimeDelta::milliseconds(500);
    let end = Utc.timestamp_opt(week_start + 20, 0).single().unwrap()
        + TimeDelta::milliseconds(200);
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(
            href("subsecond"),
            vec![timed("subsecond", "Subsecond", start, end)],
        )],
    );
    let projected = project_view(&fixture, 0, plain_style).expect("subsecond fixture");
    assert_eq!(
        projected.instances[0].spans,
        vec![CalendarDialSpan {
            start_second: 11,
            end_second: 21,
            offset_seconds: Some(3 * 3600),
        }]
    );
    assert!(projected.hits(0, 10).is_empty());
    assert_eq!(titles(&projected.hits(0, 11)), vec!["Subsecond"]);
    assert_eq!(titles(&projected.hits(0, 20)), vec!["Subsecond"]);
    assert!(projected.hits(0, 21).is_empty());
}

// ---- DST fall and spring -------------------------------------------------

#[test]
fn fall_back_keeps_two_hours_by_offset_and_never_duplicates_a_split_instance() {
    let zone = ny_fall();
    let data = vcalendar(concat!(
        "BEGIN:VEVENT\r\nUID:fall\r\nRECURRENCE-ID:20261101T053000Z\r\nDTSTART:20261101T053000Z\r\nDTEND:20261101T060000Z\r\nSUMMARY:First 01:30\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:fall\r\nRECURRENCE-ID:20261101T063000Z\r\nDTSTART:20261101T063000Z\r\nDTEND:20261101T070000Z\r\nSUMMARY:Second 01:30\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:span\r\nDTSTART:20261101T053000Z\r\nDTEND:20261101T070000Z\r\nSUMMARY:Span\r\nEND:VEVENT\r\n"
    ));
    let events = parse_calendar_data(&data, zone.calendar_week(), None).expect("local iCal fixture");
    assert_eq!(events.len(), 3);
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(href("fall"), events)],
    );
    let projected = project_view(&fixture, 0, plain_style).expect("fall projection");
    assert_eq!(projected.layers.len(), 1);
    assert_eq!(projected.instances.len(), 3);
    let by_title = |title: &str| {
        projected
            .instances
            .iter()
            .find(|instance| instance.event.title == title)
            .unwrap_or_else(|| panic!("missing instance {title}"))
    };
    let first = by_title("First 01:30");
    let second = by_title("Second 01:30");
    let span = by_title("Span");
    assert_eq!(first.spans.len(), 1);
    assert_eq!(second.spans.len(), 1);
    assert_eq!(first.spans[0].offset_seconds, Some(-4 * 3600));
    assert_eq!(second.spans[0].offset_seconds, Some(-5 * 3600));
    assert_eq!(first.spans[0].start_second, 6 * 86_400 + 5400);
    assert_eq!(second.spans[0].start_second, 6 * 86_400 + 5400);
    assert_eq!(span.spans.len(), 2, "one instance is split by the offset change");
    assert_eq!(
        span.spans,
        vec![
            CalendarDialSpan {
                start_second: 6 * 86_400 + 3600,
                end_second: 6 * 86_400 + 7200,
                offset_seconds: Some(-5 * 3600),
            },
            CalendarDialSpan {
                start_second: 6 * 86_400 + 5400,
                end_second: 6 * 86_400 + 7200,
                offset_seconds: Some(-4 * 3600),
            },
        ]
    );

    // Identity includes the layer plus UID/RECURRENCE-ID/source order. The
    // two fall-back copies share UID, title and dial interval but stay apart.
    assert_eq!(first.id.yandex_uid(), second.id.yandex_uid());
    assert_ne!(first.id.yandex_recurrence_id(), second.id.yandex_recurrence_id());
    assert_ne!(first.id, second.id);
    assert_eq!(first.id.layer, second.id.layer);
    assert!(matches!(first.id.event, CalendarEventKey::Yandex { recurrence_id: Some(RecurrenceId::DateTime(_)), .. }));
    assert_eq!(first.id.source_index, 0);
    assert_eq!(second.id.source_index, 2);

    // Sunday 01:15 local: only the EST part of Span is already active.
    let dial_0115 = 6 * 86_400 + 3600 + 15 * 60;
    let at_0115 = projected.hits(0, dial_0115);
    assert_eq!(titles(&at_0115), vec!["Span"]);
    assert_eq!(at_0115[0].offset_seconds, vec![-5 * 3600]);
    // Sunday 01:45 local: both copies of the hour plus the spanning event.
    let dial_0145 = 6 * 86_400 + 6300;
    let at_0145 = projected.hits(0, dial_0145);
    assert_eq!(
        titles(&at_0145),
        vec!["First 01:30", "Span", "Second 01:30"]
    );
    assert_eq!(at_0145[0].offset_seconds, vec![-4 * 3600]);
    assert_eq!(at_0145[1].offset_seconds, vec![-5 * 3600, -4 * 3600]);
    assert_eq!(at_0145[2].offset_seconds, vec![-5 * 3600]);
    // The span has two parts in the index but appears once in hits.
    assert_eq!(
        at_0145
            .iter()
            .filter(|hit| hit.instance.event.title == "Span")
            .count(),
        1
    );
    assert!(projected.hits(0, 6 * 86_400 + 9000).is_empty());
    // Drawing is allowed to merge arcs; the index still has 3 instances and
    // 4 spans (First 1 + Second 1 + Span 2), not one merged range.
    assert_eq!(projected.layers[0].ring.active_ranges, vec![(8700, 8760)]);
    assert_eq!(projected.instances.len(), 3);
    assert_eq!(
        projected.index.spans_for_layer(0).len(),
        projected
            .instances
            .iter()
            .map(|instance| instance.spans.len())
            .sum::<usize>()
    );
    assert!(projected.index.spans_for_layer(0).len() >= 4);
}

#[test]
fn spring_forward_gap_has_no_arc_and_splits_offsets() {
    let zone = ny_spring();
    let data = vcalendar(
        "BEGIN:VEVENT\r\nUID:spring\r\nDTSTART:20260308T063000Z\r\nDTEND:20260308T073000Z\r\nSUMMARY:Spring span\r\nEND:VEVENT\r\n",
    );
    let events = parse_calendar_data(&data, zone.calendar_week(), None).expect("spring fixture");
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(href("spring"), events)],
    );
    let projected = project_view(&fixture, 0, plain_style).expect("spring projection");
    let instance = &projected.instances[0];
    let sunday = 6 * 86_400;
    assert_eq!(
        instance.spans,
        vec![
            CalendarDialSpan {
                start_second: sunday + 5400,
                end_second: sunday + 7200,
                offset_seconds: Some(-5 * 3600),
            },
            CalendarDialSpan {
                start_second: sunday + 3 * 3600,
                end_second: sunday + 3 * 3600 + 1800,
                offset_seconds: Some(-4 * 3600),
            },
        ]
    );
    let before_gap = sunday + 1 * 3600 + 59 * 60 + 59;
    assert_eq!(titles(&projected.hits(0, before_gap)), vec!["Spring span"]);
    for missing in [
        sunday + 2 * 3600,
        sunday + 2 * 3600 + 30 * 60,
        sunday + 2 * 3600 + 59 * 60 + 59,
    ] {
        assert!(projected.hits(0, missing).is_empty(), "missing local hour must stay a gap");
    }
    assert_eq!(titles(&projected.hits(0, sunday + 3 * 3600)), vec!["Spring span"]);
    assert!(projected.hits(0, sunday + 3 * 3600 + 1800).is_empty());
    assert_eq!(
        projected.layers[0].ring.active_ranges,
        vec![(8730, 8760), (8820, 8850)],
        "the spring gap in the drawn ranges is intentional"
    );
}

// ---- DATE and floating ------------------------------------------------

#[test]
fn date_uses_calendar_dates_fills_the_full_local_date_and_clips_by_dates() {
    let zone = ny_spring();
    let sunday_start = naive(2026, 3, 8);
    let monday_end = naive(2026, 3, 9);
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(
            href("dates"),
            vec![
                all_day("date-sunday", "Date Sunday", sunday_start, monday_end),
                all_day(
                    "date-clipped",
                    "Date clipped",
                    naive(2026, 3, 1),
                    naive(2026, 3, 10),
                ),
            ],
        )],
    );
    let projected = project_view(&fixture, 0, plain_style).expect("DATE fixture");
    assert_eq!(projected.instances.len(), 2);
    let sunday = projected
        .instances
        .iter()
        .find(|instance| instance.event.title == "Date Sunday")
        .unwrap();
    assert_eq!(
        sunday.spans,
        vec![CalendarDialSpan {
            start_second: 6 * 86_400,
            end_second: 7 * 86_400,
            offset_seconds: None,
        }]
    );
    assert!(sunday.event.all_day);
    // A DATE covers the absent local hour too: its dates, not UTC windows,
    // define the projection.
    let missing_hour = 6 * 86_400 + 2 * 3600 + 30 * 60;
    assert_eq!(titles(&projected.hits(0, missing_hour)), vec!["Date Sunday", "Date clipped"]);
    assert_eq!(
        projected.hits(0, DIAL_SECONDS_PER_WEEK - 1)
            .iter()
            .filter(|hit| hit.instance.event.title == "Date Sunday")
            .count(),
        1
    );
    assert!(projected.hits(0, DIAL_SECONDS_PER_WEEK).is_empty());
    let clipped = projected
        .instances
        .iter()
        .find(|instance| instance.event.title == "Date clipped")
        .unwrap();
    assert_eq!(
        clipped.spans,
        vec![CalendarDialSpan {
            start_second: 0,
            end_second: DIAL_SECONDS_PER_WEEK,
            offset_seconds: None,
        }]
    );
    assert_eq!(
        projected.layers[0].ring.active_ranges,
        vec![(0, DIAL_MINUTES_PER_WEEK)]
    );
}

#[test]
fn fall_back_date_covers_its_nominal_calendar_day_once() {
    let zone = ny_fall();
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(
            href("fall-date"),
            vec![all_day(
                "fall-date",
                "Fall date",
                naive(2026, 11, 1),
                naive(2026, 11, 2),
            )],
        )],
    );
    let projected = project_view(&fixture, 0, plain_style).expect("fall DATE fixture");
    assert_eq!(
        projected.instances[0].spans,
        vec![CalendarDialSpan {
            start_second: 6 * 86_400,
            end_second: 7 * 86_400,
            offset_seconds: None,
        }]
    );
    let hits = projected.hits(0, 6 * 86_400 + 1 * 3600 + 45 * 60);
    assert_eq!(titles(&hits), vec!["Fall date"]);
    assert!(hits[0].offset_seconds.is_empty(), "DATE has no repeated-hour offset");
    assert_eq!(projected.layers[0].ring.active_ranges, vec![(8640, 10_080)]);
}

#[test]
fn floating_time_is_already_resolved_by_the_library_in_the_week_zone() {
    let zone = ny_fall();
    let data = vcalendar(
        "BEGIN:VEVENT\r\nUID:floating\r\nDTSTART:20261028T093000\r\nDTEND:20261028T100000\r\nSUMMARY:Floating local\r\nEND:VEVENT\r\n",
    );
    let events = parse_calendar_data(&data, zone.calendar_week(), None).expect("floating fixture");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].start, utc(2026, 10, 28, 13, 30, 0), "floating uses the week zone");
    assert_eq!(events[0].end, utc(2026, 10, 28, 14, 0, 0));
    let expected_start = 2 * 86_400 + 9 * 3600 + 30 * 60;
    let e = timed("copy", "Copy", events[0].start, events[0].end);
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(href("floating"), vec![events[0].clone(), e])],
    );
    let projected = project_view(&fixture, 0, plain_style).expect("floating projection");
    assert_eq!(
        projected.instances[0].spans,
        vec![CalendarDialSpan {
            start_second: expected_start,
            end_second: expected_start + 30 * 60,
            offset_seconds: Some(-4 * 3600),
        }]
    );
    let hits = projected.hits(0, expected_start);
    assert_eq!(titles(&hits), vec!["Copy", "Floating local"]);
}

// ---- identity and redaction ------------------------------------------

#[test]
fn identity_separates_profile_and_calendar_even_for_identical_events() {
    let zone = ny_fall();
    let people = ids(&["alice@example.test", "bob@example.test"]);
    let shared_href = href("shared");
    let event = timed(
        "same-uid",
        "Same title",
        utc(2026, 10, 26, 14, 0, 0),
        utc(2026, 10, 26, 15, 0, 0),
    );
    let alice = profile(
        people[0],
        "alice@example.test",
        vec![visible_collection(shared_href.clone(), vec![event.clone()])],
    );
    let bob = profile(
        people[1],
        "bob@example.test",
        vec![visible_collection(shared_href, vec![event])],
    );
    let fixture = view(zone, vec![alice, bob]);
    let projected = project_view(&fixture, 0, plain_style).expect("two-profile fixture");
    assert_eq!(projected.layers.len(), 2);
    assert_eq!(projected.layers[0].id.yandex_calendar(), projected.layers[1].id.yandex_calendar());
    assert_ne!(projected.layers[0].id.yandex_profile(), projected.layers[1].id.yandex_profile());
    assert_ne!(projected.layers[0].id, projected.layers[1].id);
    assert_ne!(projected.instances[0].id, projected.instances[1].id);
    assert_eq!(projected.instances[0].id.yandex_uid(), Some("same-uid"));
    assert_eq!(projected.instances[1].id.yandex_uid(), Some("same-uid"));
    assert!(projected.instances.iter().all(|instance| instance.id.google_event_id().is_none()));
    // The same 09:00 dial second has both accounts' instances.
    let hits = projected.hits(0, 10 * 3600);
    assert_eq!(hits.len(), 1);
    assert_eq!(titles(&hits), vec!["Same title"]);
    assert_eq!(projected.hits(1, 10 * 3600).len(), 1);
    assert_eq!(
        projected.instances[0].id.layer.yandex_profile(),
        Some(people[0])
    );
    assert_eq!(
        projected.instances[1].id.layer.yandex_profile(),
        Some(people[1])
    );
}

#[test]
fn debug_never_prints_calendar_content_urls_or_identities() {
    let zone = ny_fall();
    let id = ids(&["secret-login@example.test"]).remove(0);
    let mut event = timed(
        "SECRET-UID-7",
        "SECRET-TITLE-7",
        utc(2026, 10, 26, 14, 0, 0),
        utc(2026, 10, 26, 15, 0, 0),
    );
    event.location = Some("SECRET-LOCATION-7".to_owned());
    let fixture = view(
        zone,
        vec![profile(
            id,
            "secret-login@example.test",
            vec![visible_collection(href("SECRET-CALDAV-PATH"), vec![event])],
        )],
    );
    let projected = project_view(&fixture, 0, plain_style).expect("secret fixture");
    let hit = projected
        .hits(0, 10 * 3600)
        .into_iter()
        .next()
        .expect("fixed-time hit");
    let rendered = format!(
        "{:?} {:?} {:?} {:?} {:?} {:?}",
        projected,
        projected.layers[0],
        projected.instances[0],
        projected.instances[0].spans,
        projected.index,
        hit
    );
    for sensitive in [
        "SECRET-UID-7",
        "SECRET-TITLE-7",
        "SECRET-LOCATION-7",
        "secret-login",
        "caldav",
        "SECRET-CALDAV-PATH",
    ] {
        assert!(!rendered.contains(sensitive), "{sensitive} leaked through Debug: {rendered}");
    }
    let content_debug = format!(
        "{:?} {:?} {:?}",
        projected.layers[0], projected.instances[0], hit
    );
    for date_like in ["2026", "09:00", "10:00"] {
        assert!(
            !content_debug.contains(date_like),
            "{date_like} leaked through layer/instance/hit Debug: {content_debug}"
        );
    }
}

// ---- T-001: minimal synthetic Google branch for T-006 ---------------

#[test]
fn synthetic_google_branch_carries_keys_labels_week_instances_and_stale_sessions() {
    use super::appearance::{CalendarStyle, CalendarStyleView};
    use super::coordinator::{GoogleAccountView, GoogleCalendarView, GoogleDatedInstance, GoogleInstanceTime};
    use super::identity::{
        CalendarAccountKey, CalendarCollectionKey, CalendarCollectionTarget, CalendarSession,
        GoogleAccountKey, GoogleCalendarId, GoogleCalendarKey, GoogleEventId, GoogleSub,
        SessionGeneration,
    };

    let zone = ny_fall();
    let week = *zone.calendar_week();
    let account = GoogleAccountKey::new(GoogleSub::new("SECRET-SUB-G").unwrap());
    let calendar_id = GoogleCalendarId::new("SECRET-CAL-G").unwrap();
    let key = CalendarCollectionKey::Google(GoogleCalendarKey::new(
        account.clone(),
        calendar_id.clone(),
    ));
    let CalendarCollectionKey::Google(google_key) = key.clone() else {
        unreachable!()
    };
    let style = CalendarStyle::new([5, 6, 7], 6);
    let timed_instance = GoogleDatedInstance {
        event_id: GoogleEventId::new("SECRET-EVENT-G").unwrap(),
        title: "SECRET-TITLE-G".to_owned(),
        location: Some("SECRET-LOCATION-G".to_owned()),
        time: GoogleInstanceTime::Utc {
            start: utc(2026, 10, 26, 14, 0, 0),
            end: utc(2026, 10, 26, 15, 0, 0),
        },
        transparent: false,
        tentative: false,
    };
    let date_instance = GoogleDatedInstance {
        event_id: GoogleEventId::new("event-date").unwrap(),
        title: "Date".to_owned(),
        location: None,
        time: GoogleInstanceTime::LocalDate {
            start_date: naive(2026, 10, 27),
            end_date: naive(2026, 10, 28),
        },
        transparent: true,
        tentative: true,
    };
    let make_calendar = |id: &str, selected: bool, visible: bool, week, instances: Vec<GoogleDatedInstance>| {
        GoogleCalendarView {
            calendar_id: GoogleCalendarId::new(id).unwrap(),
            display_name: Some("SECRET-NAME-G".to_owned()),
            primary: false,
            selected,
            visible,
            week: Some(week),
            instances: instances.into(),
            status: CollectionStatus::Ready,
            last_attempt_at: Some(SystemTime::UNIX_EPOCH),
            last_success_at: Some(SystemTime::UNIX_EPOCH),
            last_success_age: Some(std::time::Duration::ZERO),
            error: None,
            next_attempt_at: None,
        }
    };
    let account_view = GoogleAccountView {
        account: account.clone(),
        session: SessionGeneration::new(2),
        auth_state: super::google_store::GoogleAuthState::Active,
        paused: false,
        interval_minutes: 5,
        deleting: false,
        in_flight: false,
        last_attempt_at: None,
        last_full_success: None,
        last_full_success_age: None,
        next_refresh_at: None,
        retry_after_until: None,
        error: None,
        storage_error: None,
        calendars: vec![
            make_calendar("SECRET-CAL-G", true, true, week, vec![timed_instance, date_instance]),
            make_calendar("hidden", true, false, week, Vec::new()),
            make_calendar("unselected", false, true, week, Vec::new()),
            make_calendar("wrong-week", true, true, *ny_spring().calendar_week(), Vec::new()),
            make_calendar("empty", true, true, week, Vec::new()),
        ],
    };
    let view = CalendarView {
        version: 77,
        sampled_at: SystemTime::UNIX_EPOCH,
        zone: Some(zone),
        appearance: Default::default(),
        styles: vec![CalendarStyleView { key: key.clone(), style }],
        appearance_receipt: None,
        profiles: Vec::new(),
        google_accounts: vec![account_view],
        notice: None,
    };

    // Only the selected, visible, non-empty calendar of the view's verified
    // week is admitted: hidden, unselected, wrong-week and empty take no slot.
    let visible = view.visible_google_calendars();
    assert_eq!(visible.len(), 1);
    let (visible_account, visible_calendar) = visible[0];
    assert_eq!(visible_calendar.calendar_id, calendar_id);
    assert_eq!(visible_calendar.display_name.as_deref(), Some("SECRET-NAME-G"));
    assert_eq!(visible_calendar.collection_key(&visible_account.account), key);
    assert_eq!(view.style_for_key(&key), style);
    // The labelled instances carry event.id and either UTC interval or local DATEs.
    assert_eq!(visible_calendar.instances.len(), 2);
    assert_eq!(visible_calendar.instances[0].event_id.as_str(), "SECRET-EVENT-G");
    assert!(matches!(
        visible_calendar.instances[0].time,
        GoogleInstanceTime::Utc { .. }
    ));
    assert!(matches!(
        visible_calendar.instances[1].time,
        GoogleInstanceTime::LocalDate { start_date, end_date } if start_date == naive(2026, 10, 27) && end_date == naive(2026, 10, 28)
    ));

    // The live session target is the account+generation in this view; an old
    // command/draft target with the same stable key but an older generation
    // is stale after reconnect.
    let current = view.google_session(&account).expect("published Google session");
    assert_eq!(
        current,
        CalendarSession::new(
            CalendarAccountKey::Google(account.clone()),
            SessionGeneration::new(2)
        )
    );
    let old_session = CalendarSession::new(
        CalendarAccountKey::Google(account.clone()),
        SessionGeneration::new(1),
    );
    let old_target = CalendarCollectionTarget::new(old_session, key.clone()).unwrap();
    assert!(!old_target.is_current(&current));
    let current_target = CalendarCollectionTarget::new(current.clone(), key.clone()).unwrap();
    assert!(current_target.is_current(&current));
    // A collection of another account cannot be addressed by this session.
    let other = GoogleAccountKey::new(GoogleSub::new("other").unwrap());
    let foreign_key = CalendarCollectionKey::Google(GoogleCalendarKey::new(other, calendar_id));
    assert!(CalendarCollectionTarget::new(current, foreign_key).is_none());

    // Typed projection identities accept the Google variant and never fake a Url/ProfileId.
    let layer_id = CalendarLayerId::Google(google_key);
    assert_eq!(layer_id.provider(), super::identity::CalendarProvider::Google);
    assert!(layer_id.yandex_profile().is_none());
    assert!(layer_id.yandex_calendar().is_none());
    let instance_id = CalendarInstanceId {
        layer: layer_id.clone(),
        event: CalendarEventKey::Google {
            event_id: GoogleEventId::new("event-1").unwrap(),
        },
        source_index: 0,
    };
    assert_eq!(instance_id.google_event_id().unwrap().as_str(), "event-1");
    assert!(instance_id.yandex_uid().is_none());
    assert!(instance_id.yandex_recurrence_id().is_none());

    // Debug redacts labels, keys, ids and event content.
    let rendered = format!(
        "{:?} {:?} {:?} {:?} {:?}",
        view,
        view.google_accounts[0],
        view.google_accounts[0].calendars[0],
        view.google_accounts[0].calendars[0].instances[0],
        instance_id,
    );
    for secret in [
        "SECRET-SUB-G",
        "SECRET-CAL-G",
        "SECRET-EVENT-G",
        "SECRET-TITLE-G",
        "SECRET-LOCATION-G",
        "SECRET-NAME-G",
        "event-1",
    ] {
        assert!(!rendered.contains(secret), "{secret} leaked through Debug: {rendered}");
    }
}

// ---- T-006: Google rings in the one shared projection --------------------

use super::appearance::{CalendarStyle, CalendarStyleView};
use super::coordinator::{
    GoogleAccountView, GoogleCalendarView, GoogleDatedInstance, GoogleInstanceTime,
};
use super::google_store::GoogleAuthState;
use super::identity::{
    CalendarCollectionKey, CalendarProvider, GoogleAccountKey, GoogleCalendarId, GoogleCalendarKey,
    GoogleEventId, GoogleSub, SessionGeneration,
};
use super::tooltip::{build_tooltip, TooltipCountdownKind, TooltipNow};

fn g_account(value: &str) -> GoogleAccountKey {
    GoogleAccountKey::new(GoogleSub::new(value).unwrap())
}

fn g_calendar(id: &str) -> GoogleCalendarId {
    GoogleCalendarId::new(id).unwrap()
}

fn g_collection_key(account: &GoogleAccountKey, id: &str) -> CalendarCollectionKey {
    CalendarCollectionKey::Google(GoogleCalendarKey::new(account.clone(), g_calendar(id)))
}

fn g_timed(id: &str, title: &str, start: DateTime<Utc>, end: DateTime<Utc>) -> GoogleDatedInstance {
    GoogleDatedInstance {
        event_id: GoogleEventId::new(id).unwrap(),
        title: title.to_owned(),
        location: None,
        time: GoogleInstanceTime::Utc { start, end },
        transparent: false,
        tentative: false,
    }
}

fn g_date(id: &str, title: &str, start: NaiveDate, end: NaiveDate) -> GoogleDatedInstance {
    GoogleDatedInstance {
        event_id: GoogleEventId::new(id).unwrap(),
        title: title.to_owned(),
        location: None,
        time: GoogleInstanceTime::LocalDate { start_date: start, end_date: end },
        transparent: false,
        tentative: true,
    }
}

fn g_calendar_view(
    id: &str,
    selected: bool,
    visible: bool,
    week: Option<w_clock_calendar::CalendarWeek>,
    instances: Vec<GoogleDatedInstance>,
) -> GoogleCalendarView {
    GoogleCalendarView {
        calendar_id: g_calendar(id),
        display_name: Some(format!("Google {id}")),
        primary: false,
        selected,
        visible,
        week,
        instances: instances.into(),
        status: CollectionStatus::Ready,
        last_attempt_at: None,
        last_success_at: None,
        last_success_age: None,
        error: None,
        next_attempt_at: None,
    }
}

fn g_account_view(
    account: GoogleAccountKey,
    generation: u64,
    calendars: Vec<GoogleCalendarView>,
) -> GoogleAccountView {
    GoogleAccountView {
        account,
        session: SessionGeneration::new(generation),
        calendars,
        auth_state: GoogleAuthState::Active,
        paused: false,
        interval_minutes: 5,
        deleting: false,
        in_flight: false,
        last_attempt_at: None,
        last_full_success: None,
        last_full_success_age: None,
        next_refresh_at: None,
        retry_after_until: None,
        error: None,
        storage_error: None,
    }
}

#[test]
fn google_rings_join_one_shared_stack_and_all_intersections_come_from_the_same_projection() {
    let zone = ny_fall();
    let week = *zone.calendar_week();
    let yandex = timed(
        "yandex-uid",
        "Yandex same minute",
        utc(2026, 10, 26, 14, 0, 0),
        utc(2026, 10, 26, 15, 0, 0),
    );
    let mut fixture = single_view(
        zone.clone(),
        "alice@example.test",
        vec![visible_collection(href("yandex"), vec![yandex])],
    );
    let a = g_account("SECRET-SUB-A");
    let b = g_account("SECRET-SUB-B");
    let style_a = CalendarStyle::new([7, 8, 9], 6);
    let style_b = CalendarStyle::new([11, 12, 13], 2);
    fixture.google_accounts = vec![
        g_account_view(
            a.clone(),
            5,
            vec![
                g_calendar_view(
                    "CAL main",
                    true,
                    true,
                    Some(week),
                    vec![
                        g_timed("g-b", "Google B", utc(2026, 10, 26, 14, 0, 0), utc(2026, 10, 26, 15, 0, 0)),
                        g_date("g-date", "Google Date", naive(2026, 10, 28), naive(2026, 10, 29)),
                        g_timed("g-a", "Google A", utc(2026, 10, 26, 14, 0, 0), utc(2026, 10, 26, 15, 0, 0)),
                    ],
                ),
                g_calendar_view("hidden", true, false, Some(week), vec![g_timed("h-1", "Hidden", utc(2026, 10, 26, 14, 0, 0), utc(2026, 10, 26, 15, 0, 0))]),
                g_calendar_view("unselected", false, true, Some(week), vec![g_timed("u-1", "Unselected", utc(2026, 10, 26, 14, 0, 0), utc(2026, 10, 26, 15, 0, 0))]),
                g_calendar_view("wrong-week", true, true, Some(*ny_spring().calendar_week()), vec![g_timed("w-1", "Wrong week", utc(2026, 10, 26, 14, 0, 0), utc(2026, 10, 26, 15, 0, 0))]),
                g_calendar_view("no-week", true, true, None, vec![g_timed("n-1", "No week", utc(2026, 10, 26, 14, 0, 0), utc(2026, 10, 26, 15, 0, 0))]),
                g_calendar_view("empty", true, true, Some(week), Vec::new()),
            ],
        ),
        g_account_view(
            b.clone(),
            1,
            vec![g_calendar_view(
                "CAL main",
                true,
                true,
                Some(week),
                vec![g_timed("other-id", "Google other account", utc(2026, 10, 26, 14, 0, 0), utc(2026, 10, 26, 15, 0, 0))],
            )],
        ),
    ];
    fixture.styles = vec![
        CalendarStyleView { key: g_collection_key(&a, "CAL main"), style: style_a },
        CalendarStyleView { key: g_collection_key(&b, "CAL main"), style: style_b },
    ];

    let projected = project(&fixture, &zone, 1, plain_style).expect("mixed projection");
    assert_eq!(projected.view_version, fixture.version);
    assert_eq!(projected.local_layer_count, 1);
    assert_eq!(projected.layers.iter().map(|layer| layer.layer_index).collect::<Vec<_>>(), vec![1, 2, 3]);
    assert_eq!(projected.layers[0].id.provider(), CalendarProvider::Yandex);
    assert!(matches!(
        &projected.layers[1].id,
        CalendarLayerId::Google(key) if key == &GoogleCalendarKey::new(a.clone(), g_calendar("CAL main"))
    ));
    assert!(matches!(
        &projected.layers[2].id,
        CalendarLayerId::Google(key) if key == &GoogleCalendarKey::new(b.clone(), g_calendar("CAL main"))
    ));
    assert_eq!(projected.layers[1].ring.color, style_a.color);
    assert_eq!(projected.layers[1].ring.thickness, style_a.thickness);
    assert_eq!(projected.layers[2].ring.color, style_b.color);
    assert_eq!(projected.layers[2].ring.thickness, style_b.thickness);
    assert_eq!(projected.layers[1].display_name.as_deref(), Some("Google CAL main"));
    assert_eq!(projected.layers[1].instances.len(), 3);
    assert_eq!(projected.layers[2].instances.len(), 1);

    // Hidden, unselected, wrong-week, no-week and empty Google calendars take no slot.
    let google_layers = projected.layers.iter().filter(|layer| layer.id.provider() == CalendarProvider::Google).count();
    assert_eq!(google_layers, 2);
    assert!(!projected.instances.iter().any(|instance| {
        instance.event.title == "Hidden"
            || instance.event.title == "Unselected"
            || instance.event.title == "Wrong week"
            || instance.event.title == "No week"
    }));

    // Google identity is (sub + calendarId) + event.id; a unique event id has
    // source_index 0, independent of any other id present or input order.
    let by_id = |id: &str| {
        projected
            .instances
            .iter()
            .find(|instance| instance.id.google_event_id().map(|value| value.as_str()) == Some(id))
            .unwrap_or_else(|| panic!("missing google instance {id}"))
    };
    let a_instance = by_id("g-a");
    let b_instance = by_id("g-b");
    let date_instance = by_id("g-date");
    assert_eq!(a_instance.id.source_index, 0);
    assert_eq!(b_instance.id.source_index, 0);
    assert_eq!(date_instance.id.source_index, 0);
    assert_eq!(a_instance.event.title, "Google A");
    assert!(!a_instance.event.all_day);
    assert!(date_instance.event.all_day);
    assert_eq!(date_instance.spans, vec![CalendarDialSpan { start_second: 2 * 86_400, end_second: 3 * 86_400, offset_seconds: None }]);
    assert_eq!(by_id("other-id").layer_index, 3);

    // Reversing the input array must not change any Google identity or the
    // drawn ranges: unique event ids all keep source_index 0.
    let mut reordered = fixture.clone();
    let instances = reordered.google_accounts[0].calendars[0].instances.clone();
    reordered.google_accounts[0].calendars[0].instances = instances.iter().rev().cloned().collect::<Vec<_>>().into();
    let projected_b = project(&reordered, &zone, 1, plain_style).expect("reordered projection");
    let mut ids_a: Vec<CalendarInstanceId> = projected.instances.iter().map(|i| i.id.clone()).collect();
    let ids_b: Vec<CalendarInstanceId> = projected_b.instances.iter().map(|i| i.id.clone()).collect();
    assert_eq!(ids_a.len(), ids_b.len());
    for id in ids_a.drain(..) {
        assert!(ids_b.contains(&id), "identity changed after reordering: {id:?}");
    }
    for layer in &projected.layers {
        assert_eq!(projected_b.layers.iter().find(|l| l.id == layer.id).unwrap().ring.active_ranges, layer.ring.active_ranges);
    }

    // All hits at one dial second: both overlapping Google events of the layer
    // are returned (by title, never only the first), with the distinct UTC
    // offset. The Yandex layer is the same single shared stack.
    let ten = 10 * 3600;
    let google_hits = projected.hits(2, ten);
    let hit_titles: Vec<&str> = google_hits.iter().map(|hit| hit.instance.event.title.as_str()).collect();
    assert_eq!(hit_titles, vec!["Google A", "Google B"]);
    assert_eq!(google_hits[0].offset_seconds, vec![-4 * 3600]);
    assert_eq!(google_hits[1].offset_seconds, vec![-4 * 3600]);
    assert_eq!(titles(&projected.hits(1, ten)), vec!["Yandex same minute"]);
    assert!(projected.hits(2, ten - 1).is_empty());
    assert!(projected.hits(2, ten + 3600).is_empty());
    assert_eq!(titles(&projected.hits(2, 2 * 86_400 + 12 * 3600)), vec!["Google Date"]);
    assert!(projected.hits(2, 2 * 86_400 + 12 * 3600)[0].offset_seconds.is_empty());

    // Calendar label, title, local times, offset and countdown all come from
    // this one accepted projection.
    let now = TooltipNow { utc_second: utc(2026, 10, 26, 14, 30, 0).timestamp(), local_second: ten + 1800 };
    let tip = build_tooltip(&projected, 2, ten, now).expect("tooltip from the same projection");
    assert_eq!(tip.calendar, "Google CAL main");
    assert_eq!(tip.matches.len(), 2);
    assert_eq!(tip.matches[0].title, "Google A");
    assert_eq!(tip.matches[0].when, "ПН, 26.10.2026 · 10:00–11:00");
    assert_eq!(tip.matches[0].offset.as_deref(), Some("UTC-04:00"));
    let countdown = tip.matches[0].countdown.expect("countdown");
    assert_eq!(countdown.kind, TooltipCountdownKind::UntilEnd);
    assert_eq!(countdown.minutes, 30);
    assert_eq!(projected.instances[tip.matches[0].instance_index].event.title, "Google A");

    // Debug never prints labels, sub, calendar ids, event ids or titles.
    let rendered = format!(
        "{:?} {:?} {:?} {:?}",
        projected,
        projected.layers[1],
        projected.instances.iter().find(|i| i.event.title == "Google A").unwrap(),
        fixture.google_accounts[0],
    );
    for secret in [
        "SECRET-SUB-A",
        "SECRET-SUB-B",
        "CAL main",
        "g-a",
        "g-b",
        "g-date",
        "Google A",
        "Google B",
        "Google Date",
        "hidden",
        "unselected",
        "wrong-week",
        "no-week",
    ] {
        assert!(!rendered.contains(secret), "{secret} leaked through Debug: {rendered}");
    }
}

#[test]
fn google_utc_date_dst_spans_are_clipped_and_portable() {
    let zone = ny_fall();
    let week = *zone.calendar_week();
    let account = g_account("sub-dst");
    let mut fixture = view(zone.clone(), Vec::new());
    fixture.google_accounts = vec![g_account_view(
        account.clone(),
        3,
        vec![g_calendar_view(
            "dst",
            true,
            true,
            Some(week),
            vec![
                g_timed("span", "Google span", utc(2026, 11, 1, 5, 30, 0), utc(2026, 11, 1, 7, 30, 0)),
                g_timed("early", "Google clipped start", utc(2026, 10, 25, 1, 0, 0), utc(2026, 10, 26, 5, 0, 0)),
                g_timed("late", "Google clipped end", utc(2026, 11, 2, 4, 0, 0), utc(2026, 11, 2, 6, 0, 0)),
                g_date("date", "Google date", naive(2026, 10, 27), naive(2026, 10, 29)),
            ],
        )],
    )];
    let projected = project(&fixture, &zone, 0, plain_style).expect("google DST projection");
    assert_eq!(projected.week_monday, naive(2026, 10, 26));
    let by_id = |id: &str| {
        projected
            .instances
            .iter()
            .find(|instance| instance.id.google_event_id().map(|value| value.as_str()) == Some(id))
            .unwrap_or_else(|| panic!("missing google instance {id}"))
    };
    let sunday = 6 * 86_400;
    let span = by_id("span");
    assert_eq!(
        span.spans,
        vec![
            CalendarDialSpan { start_second: sunday + 3600, end_second: sunday + 9000, offset_seconds: Some(-5 * 3600) },
            CalendarDialSpan { start_second: sunday + 5400, end_second: sunday + 7200, offset_seconds: Some(-4 * 3600) },
        ]
    );
    let hits = projected.hits(0, sunday + 6300);
    assert_eq!(titles(&hits), vec!["Google span"]);
    assert_eq!(hits[0].offset_seconds, vec![-5 * 3600, -4 * 3600]);
    assert_eq!(by_id("early").spans, vec![CalendarDialSpan { start_second: 0, end_second: 3600, offset_seconds: Some(-4 * 3600) }]);
    let late = by_id("late");
    assert_eq!(late.spans.len(), 1);
    assert_eq!(late.spans[0].start_second, sunday + 23 * 3600);
    assert_eq!(late.spans[0].end_second, DIAL_SECONDS_PER_WEEK);
    assert_eq!(late.spans[0].offset_seconds, Some(-5 * 3600));
    let date = by_id("date");
    assert_eq!(date.spans, vec![CalendarDialSpan { start_second: 86_400, end_second: 3 * 86_400, offset_seconds: None }]);
    assert_eq!(titles(&projected.hits(0, 86_400 + 12 * 3600)), vec!["Google date"]);

    // Spring forward: a Google UTC interval is split at the offset change and
    // the missing local hour stays empty.
    let spring = ny_spring();
    let spring_week = *spring.calendar_week();
    let spring_account = g_account("sub-spring");
    let mut spring_fixture = view(spring.clone(), Vec::new());
    spring_fixture.google_accounts = vec![g_account_view(
        spring_account,
        1,
        vec![g_calendar_view(
            "spring",
            true,
            true,
            Some(spring_week),
            vec![g_timed("spring-span", "Google spring", utc(2026, 3, 8, 6, 30, 0), utc(2026, 3, 8, 7, 30, 0))],
        )],
    )];
    let spring_projected = project(&spring_fixture, &spring, 0, plain_style).expect("google spring projection");
    let spring_span = &spring_projected.instances[0];
    assert_eq!(
        spring_span.spans,
        vec![
            CalendarDialSpan { start_second: sunday + 5400, end_second: sunday + 7200, offset_seconds: Some(-5 * 3600) },
            CalendarDialSpan { start_second: sunday + 3 * 3600, end_second: sunday + 3 * 3600 + 1800, offset_seconds: Some(-4 * 3600) },
        ]
    );
    for missing in [sunday + 2 * 3600, sunday + 2 * 3600 + 30 * 60, sunday + 2 * 3600 + 59 * 60 + 59] {
        assert!(spring_projected.hits(0, missing).is_empty(), "missing local hour must stay a gap");
    }
    assert_eq!(titles(&spring_projected.hits(0, sunday + 3 * 3600)), vec!["Google spring"]);

    // The explicit zone must be exactly the zone bound in the view.
    assert_eq!(project(&fixture, &spring, 0, plain_style), Err(CalendarProjectionError::ZoneMismatch));
    let mut no_zone = fixture.clone();
    no_zone.zone = None;
    assert_eq!(project(&no_zone, &zone, 0, plain_style), Err(CalendarProjectionError::MissingZone));
}

#[test]
fn google_full_instance_id_is_stable_when_neighbour_event_ids_are_added_or_removed() {
    let zone = ny_fall();
    let week = *zone.calendar_week();
    let account = g_account("sub-stable");
    let make = |events: &[(&str, u32)]| {
        let instances: Vec<GoogleDatedInstance> = events
            .iter()
            .map(|(id, hour)| {
                g_timed(
                    id,
                    id,
                    utc(2026, 10, 26, *hour, 0, 0),
                    utc(2026, 10, 26, *hour + 1, 0, 0),
                )
            })
            .collect();
        let mut v = view(zone.clone(), Vec::new());
        v.google_accounts = vec![g_account_view(
            account.clone(),
            1,
            vec![g_calendar_view("stable", true, true, Some(week), instances)],
        )];
        v
    };

    let base = make(&[("g-a", 14), ("g-b", 15)]);
    let base_projection = project(&base, &zone, 0, plain_style).expect("base projection");
    let full_id = |projection: &CalendarProjection, event_id: &str| {
        projection
            .instances
            .iter()
            .find(|instance| {
                instance.id.google_event_id().map(|value| value.as_str()) == Some(event_id)
            })
            .unwrap_or_else(|| panic!("missing {event_id}"))
            .id
            .clone()
    };
    let before_a = full_id(&base_projection, "g-a");
    let before_b = full_id(&base_projection, "g-b");
    assert_eq!(before_a.source_index, 0, "a unique Google event id has source_index 0");
    assert_eq!(before_b.source_index, 0, "a unique Google event id has source_index 0");

    // Insert neighbours that sort before and after the existing ids: the full
    // CalendarInstanceId of the existing instances must not change at all.
    let added = make(&[("a-000", 12), ("g-a", 14), ("g-b", 15), ("z-999", 16)]);
    let added_projection = project(&added, &zone, 0, plain_style).expect("added projection");
    assert_eq!(full_id(&added_projection, "g-a"), before_a);
    assert_eq!(full_id(&added_projection, "g-b"), before_b);
    assert_eq!(full_id(&added_projection, "a-000").source_index, 0);
    assert_eq!(full_id(&added_projection, "z-999").source_index, 0);

    // Remove the other neighbour: the remaining unique id is still the same.
    let removed = make(&[("g-a", 14)]);
    let removed_projection = project(&removed, &zone, 0, plain_style).expect("removed projection");
    assert_eq!(full_id(&removed_projection, "g-a"), before_a);

    // Only an actual duplicate id gets an ordinal, and that ordinal is bounded
    // to its own duplicates; other ids remain 0 and unaffected by neighbours.
    let duplicate = make(&[("dup", 14), ("dup", 15)]);
    let duplicate_projection = project(&duplicate, &zone, 0, plain_style).expect("duplicate projection");
    let mut duplicates: Vec<&CalendarInstance> = duplicate_projection
        .instances
        .iter()
        .filter(|instance| instance.id.google_event_id().map(|value| value.as_str()) == Some("dup"))
        .collect();
    duplicates.sort_by_key(|instance| instance.id.source_index);
    assert_eq!(duplicates.len(), 2);
    assert_eq!(duplicates[0].id.source_index, 0);
    assert_eq!(duplicates[1].id.source_index, 1);
    assert_ne!(duplicates[0].id, duplicates[1].id);
    let duplicate_with_neighbor = make(&[("aaa-before", 12), ("dup", 14), ("dup", 15), ("zzz-after", 16)]);
    let neighbor_projection = project(&duplicate_with_neighbor, &zone, 0, plain_style).expect("duplicate neighbor projection");
    let mut neighbor_duplicates: Vec<&CalendarInstance> = neighbor_projection
        .instances
        .iter()
        .filter(|instance| instance.id.google_event_id().map(|value| value.as_str()) == Some("dup"))
        .collect();
    neighbor_duplicates.sort_by_key(|instance| instance.id.source_index);
    assert_eq!(neighbor_duplicates.len(), 2);
    for (left, right) in duplicates.iter().zip(neighbor_duplicates.iter()) {
        assert_eq!(left.id, right.id, "duplicate ordinals must not depend on neighbours");
    }
}

// ---- C-GOOGLE-FREE-EVENTS: transparent=true is not busy time -------------

#[test]
fn google_transparent_utc_and_date_instances_are_not_projected_or_hit() {
    let zone = ny_fall();
    let week = *zone.calendar_week();
    let account = g_account("sub-transparent");
    let opaque_utc = g_timed(
        "opaque-utc",
        "Opaque UTC",
        utc(2026, 10, 26, 14, 0, 0),
        utc(2026, 10, 26, 15, 0, 0),
    );
    let mut free_utc = g_timed(
        "free-utc",
        "Free UTC",
        utc(2026, 10, 27, 14, 0, 0),
        utc(2026, 10, 27, 15, 0, 0),
    );
    free_utc.transparent = true;
    let opaque_date = g_date("opaque-date", "Opaque Date", naive(2026, 10, 28), naive(2026, 10, 29));
    let mut free_date = g_date("free-date", "Free Date", naive(2026, 10, 29), naive(2026, 10, 30));
    free_date.transparent = true;

    let mut fixture = view(zone.clone(), Vec::new());
    fixture.google_accounts = vec![g_account_view(
        account.clone(),
        1,
        vec![g_calendar_view(
            "free-mixed",
            true,
            true,
            Some(week),
            vec![opaque_utc, free_utc, opaque_date, free_date],
        )],
    )];
    let projected = project(&fixture, &zone, 0, plain_style).expect("mixed transparent projection");
    assert_eq!(projected.layers.len(), 1);
    let layer = &projected.layers[0];
    assert_eq!(layer.layer_index, 0);
    assert_eq!(layer.instances.len(), 2, "only the two opaque events are instances");
    let ids: Vec<&str> = projected
        .instances
        .iter()
        .map(|instance| instance.id.google_event_id().unwrap().as_str())
        .collect();
    assert_eq!(ids, vec!["opaque-utc", "opaque-date"]);
    assert!(projected.instances.iter().all(|instance| instance.event.title.contains("Opaque")));
    assert!(!projected.instances.iter().any(|instance| instance.event.title.contains("Free")));

    // Opaque UTC and opaque DATE keep exactly the same spans and offsets.
    assert_eq!(
        projected.instances[0].spans,
        vec![CalendarDialSpan {
            start_second: 10 * 3600,
            end_second: 11 * 3600,
            offset_seconds: Some(-4 * 3600),
        }]
    );
    assert_eq!(
        projected.instances[1].spans,
        vec![CalendarDialSpan {
            start_second: 2 * 86_400,
            end_second: 3 * 86_400,
            offset_seconds: None,
        }]
    );
    assert_eq!(layer.ring.active_ranges, vec![(600, 660), (2880, 4320)]);

    // No hits at a dial second where only a transparent UTC or DATE would be.
    assert!(projected.hits(0, 86_400 + 10 * 3600 + 60).is_empty(), "transparent UTC gives no hit");
    assert!(projected.hits(0, 3 * 86_400 + 60).is_empty(), "transparent DATE gives no hit");
    assert_eq!(titles(&projected.hits(0, 10 * 3600 + 60)), vec!["Opaque UTC"]);
    assert_eq!(titles(&projected.hits(0, 2 * 86_400 + 60)), vec!["Opaque Date"]);
    // The index also carries only the opaque instances' spans.
    let index_spans = &projected.index.layers[0].spans;
    assert_eq!(index_spans.len(), 2);
    let indexed: Vec<&str> = index_spans
        .iter()
        .map(|span| projected.instances[span.instance_index].event.title.as_str())
        .collect();
    assert_eq!(indexed, vec!["Opaque UTC", "Opaque Date"]);
    let now = TooltipNow { utc_second: 0, local_second: 0 };
    assert!(build_tooltip(&projected, 0, 86_400 + 10 * 3600 + 60, now).is_none());
    assert!(build_tooltip(&projected, 0, 3 * 86_400 + 60, now).is_none());
    assert_eq!(build_tooltip(&projected, 0, 10 * 3600 + 60, now).unwrap().matches[0].title, "Opaque UTC");
}

#[test]
fn five_transparent_google_all_day_home_events_leave_only_the_opaque_ranges() {
    let zone = moscow_week();
    let week = *zone.calendar_week();
    let account = g_account("sub-home");
    let mut instances = Vec::new();
    for (start, end) in [
        (naive(2026, 12, 28), naive(2026, 12, 29)),
        (naive(2026, 12, 29), naive(2026, 12, 30)),
        (naive(2026, 12, 30), naive(2026, 12, 31)),
        (naive(2026, 12, 31), naive(2027, 1, 1)),
        (naive(2027, 1, 1), naive(2027, 1, 2)),
    ] {
        let mut home = g_date("home", "Дом", start, end);
        home.transparent = true;
        instances.push(home);
    }
    let meeting_one = g_timed(
        "meeting-one",
        "Встреча 1",
        utc(2026, 12, 28, 7, 0, 0),
        utc(2026, 12, 28, 8, 0, 0),
    );
    let meeting_two = g_timed(
        "meeting-two",
        "Встреча 2",
        utc(2026, 12, 30, 12, 0, 0),
        utc(2026, 12, 30, 13, 0, 0),
    );
    let opaque_date = g_date("opaque-day", "Непрозрачный день", naive(2026, 12, 31), naive(2027, 1, 1));
    instances.push(meeting_one);
    instances.push(meeting_two);
    instances.push(opaque_date);

    let mut fixture = view(zone.clone(), Vec::new());
    fixture.google_accounts = vec![g_account_view(
        account,
        1,
        vec![g_calendar_view("home", true, true, Some(week), instances)],
    )];
    let projected = project(&fixture, &zone, 0, plain_style).expect("home projection");
    assert_eq!(projected.layers.len(), 1);
    assert_eq!(projected.instances.len(), 3);
    assert!(projected.instances.iter().all(|instance| instance.event.title != "Дом"));
    // Only the union of the opaque meeting/date spans (Moscow is UTC+3):
    // Monday 10–11, Wednesday 15–16, Thursday 00:00 to Friday 00:00.
    assert_eq!(
        projected.layers[0].ring.active_ranges,
        vec![(600, 660), (3780, 3840), (4320, 5760)]
    );
    for dial in [
        0,
        3600,
        86_400 + 12 * 3600,
        2 * 86_400 + 60,
        4 * 86_400 + 60,
        5 * 86_400 - 1,
    ] {
        assert!(
            projected.hits(0, dial).is_empty(),
            "a transparent Home day must not mask dial second {dial}"
        );
    }
    assert_eq!(titles(&projected.hits(0, 10 * 3600 + 60)), vec!["Встреча 1"]);
    assert_eq!(titles(&projected.hits(0, 2 * 86_400 + 15 * 3600 + 60)), vec!["Встреча 2"]);
    assert_eq!(titles(&projected.hits(0, 3 * 86_400 + 60)), vec!["Непрозрачный день"]);
    assert_eq!(projected.index.layers[0].spans.len(), 3);
    assert!(projected.index.layers[0].spans.iter().all(|span| {
        projected.instances[span.instance_index].event.title != "Дом"
    }));
    let now = TooltipNow { utc_second: 0, local_second: 0 };
    assert!(build_tooltip(&projected, 0, 86_400 + 12 * 3600, now).is_none());
}

#[test]
fn all_transparent_google_calendar_creates_no_layer_and_does_not_shift_indexes() {
    let zone = ny_fall();
    let week = *zone.calendar_week();
    let account = g_account("sub-all-free");
    let mut free_utc = g_timed(
        "all-free-utc",
        "All free UTC",
        utc(2026, 10, 26, 14, 0, 0),
        utc(2026, 10, 26, 15, 0, 0),
    );
    free_utc.transparent = true;
    let mut free_date = g_date("all-free-date", "All free DATE", naive(2026, 10, 27), naive(2026, 10, 28));
    free_date.transparent = true;
    let mut fixture = view(zone.clone(), Vec::new());
    fixture.google_accounts = vec![g_account_view(
        account.clone(),
        1,
        vec![
            g_calendar_view("all-free", true, true, Some(week), vec![free_utc.clone(), free_date.clone()]),
            g_calendar_view(
                "opaque",
                true,
                true,
                Some(week),
                vec![g_timed(
                    "real",
                    "Real event",
                    utc(2026, 10, 26, 14, 0, 0),
                    utc(2026, 10, 26, 15, 0, 0),
                )],
            ),
        ],
    )];
    // local_layer_count is 1: the all-transparent calendar must take no slot,
    // so the opaque Google calendar gets exactly index 1 (no shift).
    let projected = project(&fixture, &zone, 1, plain_style).expect("all-free projection");
    assert_eq!(projected.layers.len(), 1);
    assert_eq!(projected.layers[0].layer_index, 1);
    assert!(matches!(
        &projected.layers[0].id,
        CalendarLayerId::Google(key)
            if key == &GoogleCalendarKey::new(account.clone(), g_calendar("opaque"))
    ));
    assert_eq!(projected.instances.len(), 1);
    assert_eq!(projected.instances[0].event.title, "Real event");
    assert_eq!(projected.index.layers.len(), 1);
    assert_eq!(projected.index.layers[0].layer_index, 1);

    // A calendar whose every event is transparent creates no layer at all.
    let mut only_free = view(zone.clone(), Vec::new());
    only_free.google_accounts = vec![g_account_view(
        account,
        1,
        vec![g_calendar_view("all-free", true, true, Some(week), vec![free_utc, free_date])],
    )];
    let projected = project(&only_free, &zone, 0, plain_style).expect("only-free projection");
    assert!(projected.layers.is_empty());
    assert!(projected.instances.is_empty());
    assert!(projected.index.layers.is_empty());
    // The view/snapshot/visibility remain untouched: still selected, visible
    // and carrying both cached instances.
    let calendar = &only_free.google_accounts[0].calendars[0];
    assert!(only_free.google_accounts[0].calendars[0].selected);
    assert!(calendar.visible);
    assert_eq!(calendar.instances.len(), 2);
}
