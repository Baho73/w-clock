use std::cell::Cell;

use chrono::{Offset, TimeZone, Utc};
use w_clock::schedule::Date as ScheduleDate;
use w_clock_calendar::{CalendarWeek, NaiveDate, Tz};

use super::zone::{
    read_windows_zone_key, windows_id_to_iana, CalendarZoneCache, WindowsTimeZoneProbe,
    WindowsZoneKey, ZoneUnavailable, ZoneUnavailableKind,
};

fn day(year: u16, month: u8, day: u8) -> ScheduleDate {
    ScheduleDate::new(year, month, day).expect("valid test date")
}

fn naive(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("valid test date")
}

fn new_york() -> Tz {
    "America/New_York".parse().expect("IANA zone in chrono-tz")
}

fn tz_offset(timezone: Tz, utc_minute: i64) -> Option<i32> {
    let instant = Utc.timestamp_opt(utc_minute.checked_mul(60)?, 0).single()?;
    let seconds = timezone
        .offset_from_utc_datetime(&instant.naive_utc())
        .fix()
        .local_minus_utc();
    assert_eq!(seconds % 60, 0);
    i32::try_from(seconds / 60).ok()
}

fn first_transition(timezone: Tz, start: i64, end: i64) -> i64 {
    let mut previous = tz_offset(timezone, start).expect("offset at week start");
    for minute in (start + 1)..=end {
        let current = tz_offset(timezone, minute).expect("offset inside the week");
        if current != previous {
            return minute;
        }
        previous = current;
    }
    panic!("no offset transition in this week");
}

struct FakeWindows {
    key: Result<WindowsZoneKey, ZoneUnavailable>,
    offsets: Box<dyn Fn(i64) -> Option<i32>>,
    key_calls: Cell<usize>,
    offset_calls: Cell<usize>,
}

impl FakeWindows {
    fn new(key: Result<WindowsZoneKey, ZoneUnavailable>, offsets: impl Fn(i64) -> Option<i32> + 'static) -> Self {
        Self {
            key,
            offsets: Box::new(offsets),
            key_calls: Cell::new(0),
            offset_calls: Cell::new(0),
        }
    }

    fn key_only(name: &str, daylight_saving_disabled: bool) -> Self {
        Self::new(Ok(WindowsZoneKey::new(name, daylight_saving_disabled)), |minute| {
            Some(tz_offset(new_york(), minute).expect("New York offset"))
        })
    }
}

impl WindowsTimeZoneProbe for FakeWindows {
    fn key(&self) -> Result<WindowsZoneKey, ZoneUnavailable> {
        self.key_calls.set(self.key_calls.get() + 1);
        self.key.clone()
    }

    fn offset_minutes_at(&self, utc_minute: i64) -> Option<i32> {
        self.offset_calls.set(self.offset_calls.get() + 1);
        (self.offsets)(utc_minute)
    }
}

fn fixed_zone(name: &str, daylight_saving_disabled: bool, offset: i32) -> FakeWindows {
    FakeWindows::new(Ok(WindowsZoneKey::new(name, daylight_saving_disabled)), move |_| Some(offset))
}

#[test]
fn real_icu_from_system32_maps_known_windows_ids_with_the_world_region() {
    assert_eq!(
        windows_id_to_iana("Russian Standard Time").expect("real ICU mapping"),
        "Europe/Moscow"
    );
    assert_eq!(
        windows_id_to_iana("Eastern Standard Time").expect("real ICU mapping"),
        "America/New_York"
    );
    assert_eq!(
        windows_id_to_iana("Belarus Standard Time").expect("real ICU mapping"),
        "Europe/Minsk"
    );
    let unknown = windows_id_to_iana("W-Clock No Such Windows Zone").expect_err("unknown id");
    assert_eq!(unknown.kind(), ZoneUnavailableKind::WindowsZoneUnmapped);
    assert!(unknown.reason().contains("W-Clock No Such Windows Zone"));
    assert_eq!(
        windows_id_to_iana("").expect_err("empty id").kind(),
        ZoneUnavailableKind::WindowsZoneNameEmpty
    );
}

#[test]
fn real_local_windows_zone_name_is_readable_and_mappable_without_changing_it() {
    let before = read_windows_zone_key().expect("GetDynamicTimeZoneInformation");
    assert!(!before.name().is_empty());
    let iana = windows_id_to_iana(before.name()).expect("current Windows id maps in local ICU");
    let _: Tz = iana.parse().expect("mapped IANA name exists in chrono-tz");
    let after = read_windows_zone_key().expect("GetDynamicTimeZoneInformation again");
    assert_eq!(before.name(), after.name());
    assert_eq!(before.daylight_saving_disabled(), after.daylight_saving_disabled());
    assert_eq!(before, after, "the cheap Windows key (incl. rule signature) must be stable for caching");
}

#[test]
fn real_current_windows_zone_verifies_the_current_local_week() {
    let key = read_windows_zone_key().expect("GetDynamicTimeZoneInformation");
    let iana = windows_id_to_iana(key.name()).expect("ICU mapping for the current Windows id");
    let timezone: Tz = iana.parse().expect("chrono-tz has the mapped current zone");
    let week = CalendarWeek::containing(naive(2026, 12, 30), timezone).expect("current-week date");
    let state = CalendarZoneCache::new().update(&super::zone::SystemWindowsZone, day(2026, 12, 28));
    let zone = state.unwrap_or_else(|error| panic!("real Windows week must verify: {error}"));
    assert_eq!(zone.windows_id(), key.name());
    assert_eq!(zone.iana_id(), iana);
    assert_eq!(zone.calendar_week().monday(), week.monday());
    assert_eq!(zone.calendar_week().start_utc(), week.start_utc());
    assert_eq!(zone.calendar_week().end_utc(), week.end_utc());
}

#[test]
fn dst_weeks_in_new_york_are_167_and_169_real_hours() {
    let timezone = new_york();
    let spring = CalendarWeek::from_monday(naive(2026, 3, 2), timezone).expect("spring week");
    let fall = CalendarWeek::from_monday(naive(2026, 10, 26), timezone).expect("fall week");
    assert_eq!((spring.end_utc() - spring.start_utc()).num_hours(), 167);
    assert_eq!((fall.end_utc() - fall.start_utc()).num_hours(), 169);
    assert_eq!(spring.start_utc().timestamp(), 1_772_427_600); // 2026-03-02T05:00Z
    assert_eq!(spring.end_utc().timestamp(), 1_773_028_800); // 2026-03-09T04:00Z
    assert_eq!(fall.start_utc().timestamp(), 1_792_987_200); // 2026-10-26T04:00Z
    assert_eq!(fall.end_utc().timestamp(), 1_793_595_600); // 2026-11-02T05:00Z
}

#[test]
fn verified_new_york_dst_weeks_keep_their_167_and_169_hour_boundaries() {
    let timezone = new_york();
    let cases = [(day(2026, 3, 2), 167_i64), (day(2026, 10, 26), 169_i64)];
    for (monday, hours) in cases {
        let probe = FakeWindows::key_only("Eastern Standard Time", false);
        let cache = CalendarZoneCache::new();
        let zone = cache.update(&probe, monday).expect("Windows and IANA agree");
        assert_eq!(zone.iana_id(), "America/New_York");
        assert_eq!(zone.timezone(), timezone);
        assert_eq!(zone.calendar_week().monday(), naive(2026, if hours == 167 { 3 } else { 10 }, if hours == 167 { 2 } else { 26 }));
        assert_eq!((zone.calendar_week().end_utc() - zone.calendar_week().start_utc()).num_hours(), hours);
        assert_eq!(
            zone.offset_minutes_at(zone.calendar_week().start_utc().timestamp() / 60),
            Some(if hours == 167 { -300 } else { -240 })
        );
        assert_eq!(
            zone.offset_minutes_at((zone.calendar_week().end_utc().timestamp() / 60) - 1),
            Some(if hours == 167 { -240 } else { -300 })
        );
    }
}

#[test]
fn windows_with_dst_disabled_is_rejected_only_on_the_week_where_iana_still_has_dst() {
    // With "Adjust for daylight saving time" off, Windows keeps the standard
    // offset all year.  The same chrono-tz zone still has a DST transition in
    // spring: that week must be hidden instead of borrowing an old offset.
    let probe = fixed_zone("Eastern Standard Time", true, -300);
    let cache = CalendarZoneCache::new();
    let winter = cache.update(&probe, day(2026, 1, 5)).expect("winter offsets agree");
    assert_eq!(winter.offset_minutes_at(winter.calendar_week().start_utc().timestamp() / 60), Some(-300));
    assert_eq!(winter.daylight_saving_disabled(), true);

    let spring = cache.update(&probe, day(2026, 3, 2));
    let error = spring.expect_err("summer week must be hidden when Windows DST is off");
    assert_eq!(error.kind(), ZoneUnavailableKind::OffsetMismatch);
    assert!(error.reason().contains("календарная проекция скрыта"));
}

#[test]
fn a_transition_at_a_different_minute_is_a_transition_mismatch() {
    let timezone = new_york();
    let monday = day(2026, 3, 2);
    let week = CalendarWeek::from_monday(naive(2026, 3, 2), timezone).expect("spring week");
    let start = week.start_utc().timestamp() / 60;
    let end = week.end_utc().timestamp() / 60;
    let real = first_transition(timezone, start, end);
    let shifted = real - 8;
    let probe = FakeWindows::new(
        Ok(WindowsZoneKey::new("Eastern Standard Time", false)),
        move |minute| Some(if minute < shifted { -300 } else { -240 }),
    );
    let cache = CalendarZoneCache::new();
    let error = cache.update(&probe, monday).expect_err("transition time differs");
    assert_eq!(error.kind(), ZoneUnavailableKind::TransitionMismatch);
    assert!(error.reason().contains("календарная проекция скрыта"));
}

#[test]
fn changing_the_windows_identifier_with_the_same_offset_changes_the_version() {
    let monday = day(2026, 3, 2);
    let moscow = fixed_zone("Russian Standard Time", false, 180);
    let minsk = fixed_zone("Belarus Standard Time", false, 180);
    let cache = CalendarZoneCache::new();
    let moscow_zone = cache.update(&moscow, monday).expect("Moscow week");
    let minsk_zone = cache.update(&minsk, monday).expect("Minsk week");
    assert_eq!(moscow_zone.iana_id(), "Europe/Moscow");
    assert_eq!(minsk_zone.iana_id(), "Europe/Minsk");
    assert_eq!(moscow_zone.windows_id(), "Russian Standard Time");
    assert_eq!(minsk_zone.windows_id(), "Belarus Standard Time");
    let start = moscow_zone.calendar_week().start_utc().timestamp() / 60;
    assert_eq!(moscow_zone.offset_minutes_at(start), Some(180));
    assert_eq!(minsk_zone.offset_minutes_at(start), Some(180));
    assert_ne!(moscow_zone.version(), minsk_zone.version());
    assert_ne!(moscow_zone, minsk_zone);
}

#[test]
fn the_heavy_week_verification_is_cached_until_zone_or_monday_changes() {
    let probe = fixed_zone("Russian Standard Time", false, 180);
    let cache = CalendarZoneCache::new();
    let monday = day(2026, 3, 2);
    assert!(cache.update(&probe, monday).is_ok());
    let offset_calls_after_first = probe.offset_calls.get();
    let key_calls_after_first = probe.key_calls.get();
    assert!(offset_calls_after_first > 0, "first update verifies the week");

    assert!(cache.update(&probe, monday).is_ok());
    assert_eq!(probe.offset_calls.get(), offset_calls_after_first, "same key + Monday must not re-verify");
    assert!(probe.key_calls.get() > key_calls_after_first, "the cheap key is read every time");

    cache.invalidate();
    assert!(cache.update(&probe, monday).is_ok());
    let after_invalidate = probe.offset_calls.get();
    assert!(after_invalidate > offset_calls_after_first, "invalidate forces verification");

    assert!(cache.update(&probe, day(2026, 3, 9)).is_ok());
    assert!(probe.offset_calls.get() > after_invalidate, "a new Monday recomputes the week");
}

#[test]
fn unknown_or_failed_zone_hides_calendar_projection_and_never_reuses_the_old_week() {
    let monday = day(2026, 3, 2);
    let cache = CalendarZoneCache::new();
    let good = fixed_zone("Russian Standard Time", false, 180);
    assert!(cache.update(&good, monday).is_ok());

    let unknown = fixed_zone("W-Clock No Such Windows Zone", false, 180);
    let hidden = cache.update(&unknown, monday);
    let error = hidden.as_ref().err().expect("unknown mapping must hide the projection");
    assert_eq!(error.kind(), ZoneUnavailableKind::WindowsZoneUnmapped);
    assert!(hidden.as_ref().ok().is_none(), "the previous week is gone");
    assert!(cache.state().expect("state remembered").is_err());

    // Repeating the same unknown key still hides it; the old ready state is not resurrected.
    assert!(cache.update(&unknown, monday).is_err());
    // One valid update later is a new verified state again.
    assert!(cache.update(&good, monday).is_ok());
}

#[test]
fn a_failed_key_read_or_offset_lookup_is_an_explained_hidden_projection() {
    let monday = day(2026, 3, 2);
    let cache = CalendarZoneCache::new();
    let key_error = FakeWindows::new(
        Err(ZoneUnavailable::new(ZoneUnavailableKind::WindowsZoneRead, "тест: пояс не прочитан")),
        |_| Some(180),
    );
    let hidden = cache.update(&key_error, monday);
    let error = hidden.expect_err("key failure hides");
    assert_eq!(error.kind(), ZoneUnavailableKind::WindowsZoneRead);
    assert!(error.reason().contains("пояс не прочитан"));

    let lookup_error = FakeWindows::new(
        Ok(WindowsZoneKey::new("Russian Standard Time", false)),
        |_| None,
    );
    let hidden = cache.update(&lookup_error, monday);
    assert_eq!(
        hidden.expect_err("lookup failure hides").kind(),
        ZoneUnavailableKind::WindowsOffsetLookup
    );
}
