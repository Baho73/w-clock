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
    assert_eq!(projected.layers[0].id.calendar, good_href);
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
        project_view(&fixture, 0, |_, _| CalendarRingStyle::new([1, 2, 3], 9)).unwrap_err(),
        CalendarProjectionError::InvalidThickness { layer_index: 0, thickness: 9 }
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
    assert_eq!(first.id.uid, second.id.uid);
    assert_ne!(first.id.recurrence_id, second.id.recurrence_id);
    assert_ne!(first.id, second.id);
    assert_eq!(first.id.layer, second.id.layer);
    assert!(matches!(first.id.recurrence_id, Some(RecurrenceId::DateTime(_))));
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
    assert_eq!(projected.layers[0].id.calendar, projected.layers[1].id.calendar);
    assert_ne!(projected.layers[0].id.profile, projected.layers[1].id.profile);
    assert_ne!(projected.layers[0].id, projected.layers[1].id);
    assert_ne!(projected.instances[0].id, projected.instances[1].id);
    assert_eq!(projected.instances[0].id.uid, "same-uid");
    assert_eq!(projected.instances[1].id.uid, "same-uid");
    // The same 09:00 dial second has both accounts' instances.
    let hits = projected.hits(0, 10 * 3600);
    assert_eq!(hits.len(), 1);
    assert_eq!(titles(&hits), vec!["Same title"]);
    assert_eq!(projected.hits(1, 10 * 3600).len(), 1);
    assert_eq!(
        projected.instances[0].id.layer.profile,
        people[0]
    );
    assert_eq!(
        projected.instances[1].id.layer.profile,
        people[1]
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
