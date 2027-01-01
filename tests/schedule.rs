//! Contract tests for M-SCHEDULE (C-SCHEDULE-RINGS / T-001).
//!
//! Every fixture is bytes or an in-memory value: no clock, OS, network or file
//! mutation. The editor export, schema.json shape and Engine.validate rules
//! are the reference.

use serde_json::{json, Value};
use w_clock::schedule::{
    countdown, is_valid_color, local_datetime_at, project_week, week_monday, Country, Date,
    ExceptionPeriod, FixedLocalOffset, LocalDateTime, LocalOffset, RuleReason, Schedule,
    ScheduleList, ScheduleLoadError, ScheduleRules, TimeZone, DEEPSEEK_SCHEDULE_JSON,
    DEFAULT_THICKNESS, MAX_SCHEDULE_BYTES, MAX_THICKNESS, MIN_THICKNESS, MINUTES_PER_WEEK,
    SCHEDULE_TYPE, SCHEDULE_VERSION, SUPPORTED_MAX_YEAR, SUPPORTED_MIN_YEAR,
};

fn deepseek_value() -> Value {
    serde_json::from_str(DEEPSEEK_SCHEDULE_JSON).expect("embedded DeepSeek export is JSON")
}

fn parse_value(value: &Value) -> Result<Schedule, ScheduleLoadError> {
    let bytes = serde_json::to_vec(value).expect("test value serializes");
    Schedule::from_json(&bytes)
}

fn mutated(change: impl FnOnce(&mut Value)) -> Value {
    let mut value = deepseek_value();
    change(&mut value);
    value
}

fn assert_invalid(value: &Value) {
    assert!(
        parse_value(value).is_err(),
        "document should be rejected: {value}"
    );
}

fn invalid_detail(value: &Value) -> String {
    match parse_value(value) {
        Err(ScheduleLoadError::Invalid(error)) => error.to_string(),
        Err(other) => panic!("expected semantic rejection, got: {other}"),
        Ok(_) => panic!("document should be rejected: {value}"),
    }
}

fn date(year: u16, month: u8, day: u8) -> Date {
    Date::new(year, month, day).expect("valid test date")
}

fn custom_schedule(name: &str, color: &str, enabled: bool, countdown: bool) -> Schedule {
    let mut value = deepseek_value();
    value["name"] = json!(name);
    value["color"] = json!(color);
    value["enabled"] = json!(enabled);
    value["countdown"] = json!(countdown);
    parse_value(&value).expect("valid custom schedule")
}

fn three() -> ScheduleList {
    let mut list = ScheduleList::new();
    list.add(custom_schedule("A", "#111111", true, false))
        .expect("A adds");
    list.add(custom_schedule("B", "#222222", true, false))
        .expect("B adds");
    list.add(custom_schedule("C", "#333333", true, false))
        .expect("C adds");
    list
}

fn names(list: &ScheduleList) -> Vec<&str> {
    list.rings
        .iter()
        .map(|ring| ring.schedule.name.as_str())
        .collect()
}

// ---- the embedded export and its round trip ---------------------------------

#[test]
fn deepseek_export_is_embedded_and_has_the_editor_shape() {
    let from_file =
        Schedule::from_json(include_bytes!("../schedule/deepseek.schedule.json")).unwrap();
    let embedded = Schedule::deepseek();
    assert_eq!(embedded, from_file);
    assert_eq!(DEEPSEEK_SCHEDULE_JSON, include_str!("../schedule/deepseek.schedule.json"));

    assert_eq!(embedded.kind, SCHEDULE_TYPE);
    assert_eq!(embedded.version, SCHEDULE_VERSION);
    assert_eq!(SCHEDULE_VERSION, 1);
    assert_eq!(embedded.name, "DeepSeek −50%");
    assert_eq!(embedded.color, "#328260");
    assert!(embedded.enabled);
    assert!(embedded.countdown);
    assert_eq!(embedded.time_zone, TimeZone::Utc);
    assert_eq!(embedded.time_zone.offset_minutes(), 0);
    assert_eq!(embedded.calendar.country, Country::Cn);
    assert_eq!(embedded.calendar.years, vec![2026, 2027]);
    assert!(!embedded.calendar.use_workdays);
    assert_eq!(embedded.calendar.holidays.len(), 62);
    assert_eq!(embedded.calendar.workdays.len(), 11);
    assert_eq!(embedded.week.len(), 7);
    for day in 0..5 {
        assert_eq!(
            embedded.week[day],
            vec![[0u16, 60], [240, 360], [600, 1440]]
        );
    }
    assert_eq!(embedded.week[5], vec![[0u16, 1440]]);
    assert_eq!(embedded.week[6], vec![[0u16, 1440]]);
    assert_eq!(embedded.holiday, vec![[0u16, 1440]]);
    assert_eq!(
        embedded.workday,
        vec![[0u16, 60], [240, 360], [600, 1440]]
    );
    assert!(embedded.exceptions.is_empty());
    embedded.validate().expect("editor export is valid");

    // The first-run list seeds its local view from color, enabled and countdown.
    let starter = ScheduleList::starter();
    assert_eq!(starter.len(), 1);
    assert_eq!(starter.countdown, Some(0));
    let ring = &starter.rings[0];
    assert_eq!(ring.schedule, embedded);
    assert_eq!(ring.color, "#328260");
    assert_eq!(ring.thickness, DEFAULT_THICKNESS);
    assert_eq!(DEFAULT_THICKNESS, 4);
    assert!(ring.visible);
    assert_eq!(starter.countdown_ring().unwrap().schedule.name, "DeepSeek −50%");
    assert_eq!(starter.visible_rings().count(), 1);
    starter.validate().expect("starter list is valid");
}

#[test]
fn schedule_round_trips_and_matches_the_export_value_for_value() {
    let original = Schedule::deepseek();
    let text = original.to_json();
    let reparsed = Schedule::from_json(text.as_bytes()).unwrap();
    assert_eq!(reparsed, original);
    assert_eq!(
        serde_json::to_value(&original).unwrap(),
        deepseek_value(),
        "to_json preserves every editor field and adds none"
    );
    assert_eq!(
        Schedule::from_json_str(&original.to_json_pretty()).unwrap(),
        original
    );
    assert_eq!(original.to_json(), original.to_json());
    assert_eq!(DEEPSEEK_SCHEDULE_JSON.parse::<Value>().unwrap()["type"], "w-clock.schedule");
}

// ---- strict document shape -------------------------------------------------

#[test]
fn unknown_and_missing_fields_are_rejected_at_every_level() {
    assert_invalid(&mutated(|v| v["extra"] = json!(true)));
    assert_invalid(&mutated(|v| v["calendar"]["extra"] = json!(1)));

    for key in [
        "type", "version", "name", "color", "enabled", "countdown", "timeZone", "calendar",
        "week", "holiday", "workday", "exceptions",
    ] {
        assert_invalid(&mutated(|v| {
            v.as_object_mut().unwrap().remove(key);
        }));
    }
    for key in ["country", "years", "holidays", "workdays", "useWorkdays"] {
        assert_invalid(&mutated(|v| {
            v["calendar"].as_object_mut().unwrap().remove(key);
        }));
    }

    assert_invalid(&mutated(|v| {
        v["exceptions"] = json!([{
            "from": "2026-12-25", "to": "2026-12-25", "intervals": [], "extra": 1
        }]);
    }));
    for key in ["from", "to", "intervals"] {
        assert_invalid(&mutated(|v| {
            let mut exception = json!({
                "from": "2026-12-25", "to": "2026-12-25", "intervals": []
            });
            exception.as_object_mut().unwrap().remove(key);
            v["exceptions"] = json!([exception]);
        }));
    }
}

#[test]
fn identity_and_scalar_fields_follow_the_schema() {
    assert_invalid(&mutated(|v| v["type"] = json!("other")));
    assert_invalid(&mutated(|v| v["type"] = json!(1)));
    assert_invalid(&mutated(|v| v["version"] = json!(2)));
    assert_invalid(&mutated(|v| v["version"] = json!("1")));
    assert_invalid(&mutated(|v| v["name"] = json!("")));
    assert_invalid(&mutated(|v| v["name"] = json!(" \t\n ")));
    assert_invalid(&mutated(|v| v["name"] = json!(7)));
    for color in ["", "#12345", "#1234567", "123456", "#12345g", "#-12345", "red"] {
        assert_invalid(&mutated(|v| v["color"] = json!(color)));
    }
    assert!(parse_value(&mutated(|v| v["color"] = json!("#AbCdEf"))).is_ok());
    assert_invalid(&mutated(|v| v["enabled"] = json!("true")));
    assert_invalid(&mutated(|v| v["enabled"] = json!(1)));
    assert_invalid(&mutated(|v| v["countdown"] = json!(0)));
    for zone in ["GMT", "Europe/London", "utc", ""] {
        assert_invalid(&mutated(|v| v["timeZone"] = json!(zone)));
    }
    for zone in ["UTC", "Europe/Moscow", "Asia/Shanghai"] {
        assert!(parse_value(&mutated(|v| v["timeZone"] = json!(zone))).is_ok());
    }
    assert_invalid(&mutated(|v| v["calendar"]["country"] = json!("US")));
    assert_invalid(&mutated(|v| v["calendar"]["useWorkdays"] = json!("false")));
    assert_invalid(&mutated(|v| v["week"] = json!({})));
    assert_invalid(&mutated(|v| v["exceptions"] = json!({})));
    assert_invalid(&mutated(|v| v["holiday"] = json!([0, 60])));
}

#[test]
fn minute_intervals_are_half_open_sorted_and_bounded() {
    // Wrong pair lengths, wrong types and negative numbers are structural errors.
    assert_invalid(&mutated(|v| v["week"][0] = json!([[0]])));
    assert_invalid(&mutated(|v| v["week"][0] = json!([[0, 60, 0]])));
    assert_invalid(&mutated(|v| v["week"][0] = json!([["0", 60]])));
    assert_invalid(&mutated(|v| v["week"][0] = json!([[-1, 60]])));
    // Bounds and ordering are semantic Engine.validate checks.
    assert_invalid(&mutated(|v| v["week"][0] = json!([[0, 1441]])));
    assert_invalid(&mutated(|v| v["week"][0] = json!([[1441, 1441]])));
    assert_invalid(&mutated(|v| v["week"][0] = json!([[60, 60]])));
    assert_invalid(&mutated(|v| v["week"][0] = json!([[90, 60]])));
    assert_invalid(&mutated(|v| v["week"][0] = json!([[0, 60], [30, 90]])));
    assert_invalid(&mutated(|v| v["week"][0] = json!([[240, 360], [0, 60]])));
    assert_invalid(&mutated(|v| v["week"][0] = json!([[0, 60], [30, 90], [100, 120]])));

    // Empty days, adjacent intervals, full days and 1440 as an end are allowed.
    assert!(parse_value(&mutated(|v| v["week"][0] = json!([]))).is_ok());
    assert!(parse_value(&mutated(|v| v["week"][0] = json!([[0, 60], [60, 120]]))).is_ok());
    assert!(parse_value(&mutated(|v| v["week"][0] = json!([[0, 1440]]))).is_ok());
    assert!(parse_value(&mutated(|v| v["week"][0] = json!([[0, 60], [60, 1440]]))).is_ok());

    for (slot, expected) in [
        ("holiday", "holiday[0]"),
        ("workday", "workday[0]"),
    ] {
        let value = mutated(|v| v[slot] = json!([[90, 60]]));
        assert_eq!(invalid_detail(&value), format!("{expected}: start must be less than end (half-open [start, end))"));
    }
    let value = mutated(|v| v["holiday"] = json!([[0, 60], [30, 90]]));
    assert!(invalid_detail(&value).starts_with("holiday[1]: "));
}

#[test]
fn week_needs_exactly_seven_days() {
    assert_invalid(&mutated(|v| {
        v["week"].as_array_mut().unwrap().pop();
    }));
    assert_invalid(&mutated(|v| {
        v["week"].as_array_mut().unwrap().push(json!([]));
    }));
    let err = invalid_detail(&mutated(|v| {
        v["week"].as_array_mut().unwrap().pop();
    }));
    assert!(err.contains("week"), "unexpected error: {err}");
}

#[test]
fn calendar_years_dates_coverage_and_uniqueness_are_checked() {
    assert_invalid(&mutated(|v| v["calendar"]["years"] = json!([2019])));
    assert_invalid(&mutated(|v| v["calendar"]["years"] = json!([2100])));
    assert_invalid(&mutated(|v| v["calendar"]["years"] = json!([2026, 2026])));
    assert_invalid(&mutated(|v| {
        v["calendar"]["years"].as_array_mut().unwrap().push(json!(2026));
    }));
    assert_invalid(&mutated(|v| v["calendar"]["years"] = json!(["2026", 2027])));
    assert_invalid(&mutated(|v| v["calendar"]["years"] = json!(2026)));
    assert_invalid(&mutated(|v| v["calendar"]["years"] = json!([2027, 2026.5])));

    for bad in [
        "2026-02-29", "2026-13-01", "2026-00-10", "2026-04-31", "2026-1-01", "26-01-01",
        "2026-01-1", "2026-01-01T00:00:00", "", "2026/01/01",
    ] {
        let value = mutated(|v| v["calendar"]["holidays"][0] = json!(bad));
        assert_invalid(&value);
    }
    assert_invalid(&mutated(|v| v["calendar"]["holidays"][0] = json!("2019-12-31")));
    assert_invalid(&mutated(|v| v["calendar"]["holidays"][0] = json!("2100-01-01")));
    let message = invalid_detail(&mutated(|v| v["calendar"]["holidays"][0] = json!("2019-12-31")));
    assert!(message.starts_with("calendar.holidays[0]: year 2019"), "{message}");

    assert_invalid(&mutated(|v| {
        let first = v["calendar"]["holidays"][0].clone();
        v["calendar"]["holidays"].as_array_mut().unwrap().push(first);
    }));
    assert_invalid(&mutated(|v| v["calendar"]["holidays"][0] = json!("2025-01-01")));
    let message = invalid_detail(&mutated(|v| v["calendar"]["holidays"][0] = json!("2025-01-01")));
    assert!(message.contains("not covered by calendar.years"), "{message}");
    assert_invalid(&mutated(|v| v["calendar"]["workdays"][0] = json!("2026-02-29")));
    assert_invalid(&mutated(|v| v["calendar"]["workdays"][0] = json!("2025-01-01")));
    assert_invalid(&mutated(|v| {
        let first = v["calendar"]["workdays"][0].clone();
        v["calendar"]["workdays"].as_array_mut().unwrap().push(first);
    }));

    // Unsorted but unique years and dates are allowed by the engine.
    assert!(parse_value(&mutated(|v| {
        v["calendar"]["years"] = json!([2027, 2026]);
        v["calendar"]["holidays"] = json!(["2027-01-01", "2026-01-01"]);
    }))
    .is_ok());
    // 2024 is a leap year.
    assert!(parse_value(&mutated(|v| {
        v["calendar"]["years"] = json!([2024]);
        v["calendar"]["holidays"] = json!(["2024-02-29"]);
        v["calendar"]["workdays"] = json!([]);
    }))
    .is_ok());
    // NONE with no years is "no calendar chosen": coverage is not required.
    assert!(parse_value(&mutated(|v| {
        v["calendar"] = json!({
            "country": "NONE", "years": [], "holidays": [], "workdays": [], "useWorkdays": false
        });
    }))
    .is_ok());
}

#[test]
fn exception_periods_check_dates_order_intervals_and_inclusive_overlaps() {
    assert!(parse_value(&mutated(|v| {
        v["exceptions"] = json!([{
            "from": "2026-12-25", "to": "2026-12-25", "intervals": [[0, 1440]]
        }]);
    }))
    .is_ok());

    assert_invalid(&mutated(|v| {
        v["exceptions"] = json!([{
            "from": "2026-12-26", "to": "2026-12-25", "intervals": []
        }]);
    }));
    assert_invalid(&mutated(|v| {
        v["exceptions"] = json!([{
            "from": "2026-02-30", "to": "2026-03-01", "intervals": []
        }]);
    }));
    assert_invalid(&mutated(|v| {
        v["exceptions"] = json!([{
            "from": "2019-12-31", "to": "2020-01-01", "intervals": []
        }]);
    }));
    assert_invalid(&mutated(|v| {
        v["exceptions"] = json!([{
            "from": "2026-12-25", "to": "2026-12-26", "intervals": [[90, 60]]
        }]);
    }));
    let message = invalid_detail(&mutated(|v| {
        v["exceptions"] = json!([
            {"from": "2026-12-25", "to": "2026-12-30", "intervals": []},
            {"from": "2026-12-30", "to": "2027-01-02", "intervals": []}
        ]);
    }));
    assert!(message.starts_with("exceptions: "), "{message}");
    assert!(message.contains("overlap"), "{message}");

    // A shared boundary value (Dec 30) overlaps; adjacent days do not.
    assert_invalid(&mutated(|v| {
        v["exceptions"] = json!([
            {"from": "2026-12-25", "to": "2026-12-25", "intervals": []},
            {"from": "2026-12-25", "to": "2026-12-25", "intervals": []}
        ]);
    }));
    assert_invalid(&mutated(|v| {
        v["exceptions"] = json!([
            {"from": "2026-12-25", "to": "2026-12-31", "intervals": []},
            {"from": "2026-12-30", "to": "2027-01-05", "intervals": []}
        ]);
    }));
    assert!(parse_value(&mutated(|v| {
        v["exceptions"] = json!([
            {"from": "2026-12-25", "to": "2026-12-25", "intervals": []},
            {"from": "2026-12-26", "to": "2026-12-31", "intervals": []}
        ]);
    }))
    .is_ok());
    // Unsorted, non-overlapping periods are accepted (Engine.validate sorts a copy).
    assert!(parse_value(&mutated(|v| {
        v["exceptions"] = json!([
            {"from": "2026-12-26", "to": "2026-12-31", "intervals": []},
            {"from": "2026-12-25", "to": "2026-12-25", "intervals": []}
        ]);
    }))
    .is_ok());
}

// ---- validated parsing and typed re-validation ------------------------------

#[test]
fn typed_validate_reports_paths_after_in_memory_mutation() {
    let mut schedule = Schedule::deepseek();
    schedule.week[0] = vec![[600, 600]];
    assert_eq!(schedule.validate().unwrap_err().path, "week[0][0]");
    let message = schedule.validate().unwrap_err().to_string();
    assert!(message.contains("start must be less than end"), "{message}");

    let mut schedule = Schedule::deepseek();
    schedule.week[0] = vec![[0, 60], [30, 90]];
    assert_eq!(schedule.validate().unwrap_err().path, "week[0][1]");
    // The same mutated document is rejected by a fresh JSON import too.
    assert!(Schedule::from_json(&serde_json::to_vec(&schedule).unwrap()).is_err());

    let mut schedule = Schedule::deepseek();
    schedule.holiday = vec![[0, 1441]];
    assert_eq!(schedule.validate().unwrap_err().path, "holiday[0][1]");
    schedule.holiday = vec![[1441, 1441]];
    assert_eq!(schedule.validate().unwrap_err().path, "holiday[0][0]");

    let mut schedule = Schedule::deepseek();
    schedule.week[0] = vec![[0, 60], [60, 120]];
    schedule.validate().expect("adjacent intervals are allowed");

    let mut schedule = Schedule::deepseek();
    schedule.kind = "wrong".to_owned();
    assert_eq!(schedule.validate().unwrap_err().path, "type");
    let mut schedule = Schedule::deepseek();
    schedule.version = 2;
    assert_eq!(schedule.validate().unwrap_err().path, "version");
    let mut schedule = Schedule::deepseek();
    schedule.name = "  ".to_owned();
    assert_eq!(schedule.validate().unwrap_err().path, "name");
    let mut schedule = Schedule::deepseek();
    schedule.color = "#12345".to_owned();
    assert_eq!(schedule.validate().unwrap_err().path, "color");
    let mut schedule = Schedule::deepseek();
    schedule.time_zone = TimeZone::AsiaShanghai;
    schedule.validate().expect("zone switch is a valid document");

    assert_eq!(TimeZone::AsiaShanghai.offset_minutes(), 480);
    assert_eq!(TimeZone::EuropeMoscow.offset_minutes(), 180);
    assert_eq!(TimeZone::parse("Europe/Moscow"), Some(TimeZone::EuropeMoscow));
    assert_eq!(TimeZone::parse("europe/moscow"), None);
    assert_eq!(TimeZone::EuropeMoscow.name(), "Europe/Moscow");
    assert_eq!(Country::None.name(), "NONE");
}

#[test]
fn typed_validate_checks_calendar_and_exception_semantics() {
    let mut schedule = Schedule::deepseek();
    schedule.calendar.years.push(2026);
    let error = schedule.validate().unwrap_err();
    assert!(error.path.starts_with("calendar.years["), "{}", error.path);
    assert!(error.message.contains("repeated"), "{}", error.message);

    let mut schedule = Schedule::deepseek();
    schedule.calendar.years = vec![2024];
    schedule.calendar.holidays = vec![date(2024, 2, 29)];
    schedule.calendar.workdays = vec![];
    schedule.validate().expect("leap day covered by 2024");

    let mut schedule = Schedule::deepseek();
    schedule.calendar.holidays = vec![date(2025, 1, 1)];
    assert_eq!(schedule.validate().unwrap_err().path, "calendar.holidays[0]");

    let mut schedule = Schedule::deepseek();
    schedule.calendar.holidays = vec![date(2019, 12, 31)];
    let error = schedule.validate().unwrap_err();
    assert_eq!(error.path, "calendar.holidays[0]");
    assert!(error.message.contains("2019"), "{}", error.message);

    let mut schedule = Schedule::deepseek();
    schedule.exceptions = vec![ExceptionPeriod {
        from: date(2026, 12, 26),
        to: date(2026, 12, 25),
        intervals: vec![],
    }];
    assert_eq!(schedule.validate().unwrap_err().path, "exceptions[0]");

    let mut schedule = Schedule::deepseek();
    schedule.exceptions = vec![ExceptionPeriod {
        from: date(2019, 12, 31),
        to: date(2020, 1, 1),
        intervals: vec![],
    }];
    assert_eq!(schedule.validate().unwrap_err().path, "exceptions[0].from");

    let mut schedule = Schedule::deepseek();
    schedule.exceptions = vec![ExceptionPeriod {
        from: date(2026, 12, 25),
        to: date(2026, 12, 30),
        intervals: vec![],
    }, ExceptionPeriod {
        from: date(2026, 12, 30),
        to: date(2027, 1, 2),
        intervals: vec![],
    }];
    let error = schedule.validate().unwrap_err();
    assert_eq!(error.path, "exceptions");
    assert!(error.message.contains("overlap"), "{}", error.message);

    let mut schedule = Schedule::deepseek();
    schedule.exceptions = vec![ExceptionPeriod {
        from: date(2026, 12, 25),
        to: date(2026, 12, 25),
        intervals: vec![[90, 60]],
    }];
    assert_eq!(
        schedule.validate().unwrap_err().path,
        "exceptions[0].intervals[0]"
    );

    // Valid exceptions: unsorted in memory, non-overlapping when checked.
    let mut schedule = Schedule::deepseek();
    schedule.exceptions = vec![
        ExceptionPeriod {
            from: date(2026, 12, 26),
            to: date(2026, 12, 31),
            intervals: vec![[0, 60]],
        },
        ExceptionPeriod {
            from: date(2026, 12, 25),
            to: date(2026, 12, 25),
            intervals: vec![],
        },
    ];
    schedule.validate().expect("unordered non-overlapping exceptions are allowed");
}

#[test]
fn date_helpers_are_real_gregorian_dates() {
    assert!(Date::new(2024, 2, 29).is_some());
    assert!(Date::new(2026, 2, 29).is_none());
    assert!(Date::new(2100, 2, 29).is_none());
    assert!(Date::new(2000, 2, 29).is_some());
    assert!(Date::new(2026, 13, 1).is_none());
    assert!(Date::new(2026, 0, 1).is_none());
    assert!(Date::new(2026, 1, 0).is_none());
    assert!(Date::new(0, 1, 1).is_none());
    assert!(Date::new(2026, 4, 31).is_none());
    assert_eq!(date(2026, 12, 25).to_string(), "2026-12-25");
    assert_eq!(Date::parse("2026-12-25"), Some(date(2026, 12, 25)));
    assert_eq!(Date::parse("2026-2-25"), None);
    assert_eq!(Date::parse("2026-02-30"), None);
    assert_eq!(Date::parse("2026-02-25x"), None);
    assert_eq!(Date::parse("+026-02-25"), None);

    assert_eq!(Date::parse("1970-01-01").unwrap().ordinal(), 0);
    assert_eq!(Date::parse("1970-01-01").unwrap().weekday(), 3); // Thursday
    assert_eq!(date(2026, 12, 25).weekday(), 4); // Friday, Monday = 0
    assert_eq!(date(2026, 12, 28).weekday(), 0); // Monday
    assert_eq!(date(2024, 2, 29).ordinal() - date(2024, 2, 28).ordinal(), 1);
    assert_eq!(date(2025, 3, 1).ordinal() - date(2025, 2, 28).ordinal(), 1);
    assert_eq!(date(2026, 1, 1).ordinal() - date(2025, 1, 1).ordinal(), 365);
    assert_eq!(date(2029, 1, 1).ordinal() - date(2028, 1, 1).ordinal(), 366);
    assert_eq!(date(2026, 12, 25).year(), 2026);
    assert_eq!(date(2026, 12, 25).month(), 12);
    assert_eq!(date(2026, 12, 25).day(), 25);
    assert_eq!(
        serde_json::to_string(&date(2026, 12, 25)).unwrap(),
        "\"2026-12-25\""
    );
    assert_eq!(
        serde_json::from_str::<Date>("\"2026-12-25\"").unwrap(),
        date(2026, 12, 25)
    );
    assert!(serde_json::from_str::<Date>("\"2026-02-30\"").is_err());
    assert_eq!(SUPPORTED_MIN_YEAR, 2020);
    assert_eq!(SUPPORTED_MAX_YEAR, 2099);
    assert!(Date::new(2019, 1, 1).is_some(), "Date is a general civil date; the schedule range is validated separately");
}

#[test]
fn color_predicate_matches_the_schema_pattern() {
    for good in ["#000000", "#ffffff", "#AbCdEf", "#123456"] {
        assert!(is_valid_color(good), "{good}");
    }
    for bad in ["", "#", "123456", "#12345", "#1234567", "#12345g", "# 12345", "#１２３４５６"] {
        assert!(!is_valid_color(bad), "{bad}");
    }
    assert_eq!(MIN_THICKNESS, 1);
    assert_eq!(MAX_THICKNESS, 16);
}

#[test]
fn import_size_limit_is_exactly_one_mebibyte_and_bom_is_accepted() {
    let compact = Schedule::deepseek().to_json();
    let mut exact = compact.clone();
    exact.push_str(&" ".repeat(MAX_SCHEDULE_BYTES - exact.len()));
    assert_eq!(MAX_SCHEDULE_BYTES, 1024 * 1024);
    assert_eq!(exact.len(), MAX_SCHEDULE_BYTES);
    assert!(Schedule::from_json(exact.as_bytes()).is_ok(), "exactly 1 MiB is allowed");
    assert!(Schedule::from_json_str(&exact).is_ok());

    let mut too_big = exact.clone();
    too_big.push(' ');
    assert_eq!(too_big.len(), MAX_SCHEDULE_BYTES + 1);
    match Schedule::from_json(too_big.as_bytes()).unwrap_err() {
        ScheduleLoadError::TooLarge { size, limit } => {
            assert_eq!(size, MAX_SCHEDULE_BYTES + 1);
            assert_eq!(limit, MAX_SCHEDULE_BYTES);
        }
        other => panic!("expected TooLarge, got {other}"),
    }
    assert!(matches!(
        Schedule::from_json(&vec![b'x'; MAX_SCHEDULE_BYTES + 1]),
        Err(ScheduleLoadError::TooLarge { .. })
    ));
    assert!(matches!(
        Schedule::from_json_str(&format!("{}{exact}", " ".repeat(1))),
        Err(ScheduleLoadError::TooLarge { .. })
    ));

    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(compact.as_bytes());
    assert_eq!(Schedule::from_json(&bom).unwrap(), Schedule::deepseek());
    assert_eq!(
        Schedule::from_json_str(&format!("\u{feff}{compact}")).unwrap(),
        Schedule::deepseek()
    );
    assert!(Schedule::from_json(b"").is_err());
    assert!(Schedule::from_json(b"{}").is_err());
    assert!(Schedule::from_json(b"not json").is_err());
    assert!(Schedule::from_json(compact.as_bytes()).is_ok());
}

#[test]
fn deserializing_schedule_or_list_revalidates_instead_of_trusting_json() {
    let mut bad = deepseek_value();
    bad["week"][0] = json!([[0, 60], [30, 90]]);
    let text = serde_json::to_string(&bad).unwrap();
    assert!(serde_json::from_str::<Schedule>(&text).is_err());

    let mut good = three();
    good.set_countdown(Some(1)).unwrap();
    let saved = serde_json::to_string(&good).unwrap();
    let back: ScheduleList = serde_json::from_str(&saved).unwrap();
    assert_eq!(back, good);
    assert_eq!(
        serde_json::to_value(&good).unwrap(),
        serde_json::from_str::<Value>(&saved).unwrap()
    );

    let base = serde_json::to_value(&good).unwrap();
    let corrupt = |change: &dyn Fn(&mut Value)| {
        let mut value = base.clone();
        change(&mut value);
        assert!(
            serde_json::from_str::<ScheduleList>(&value.to_string()).is_err(),
            "stored list should be rejected: {value}"
        );
    };

    corrupt(&|v| v["rings"][0]["thickness"] = json!(0));
    corrupt(&|v| v["rings"][0]["thickness"] = json!(17));
    corrupt(&|v| v["rings"][0]["color"] = json!("red"));
    corrupt(&|v| v["rings"][0]["color"] = json!("#12345"));
    corrupt(&|v| v["rings"][0]["visible"] = json!("yes"));
    corrupt(&|v| v["rings"][0]["extra"] = json!(1));
    corrupt(&|v| v["rings"][1]["schedule"]["week"][0] = json!([[0, 60], [30, 90]]));
    corrupt(&|v| v["rings"][1]["schedule"]["version"] = json!(2));
    corrupt(&|v| v["rings"][1]["schedule"]["extra"] = json!(1));
    corrupt(&|v| {
        v["rings"][1]["schedule"].as_object_mut().unwrap().remove("week");
    });
    corrupt(&|v| v["countdown"] = json!(99));
    corrupt(&|v| v["countdown"] = json!(-1));
    corrupt(&|v| v["countdown"] = json!(1.5));
    corrupt(&|v| v["rings"][1]["visible"] = json!(false));
    corrupt(&|v| v["rings"][0]["schedule"]["calendar"]["holidays"][0] = json!("2026-02-29"));
    corrupt(&|v| v["extra"] = json!(1));
    corrupt(&|v| v["rings"] = json!({}));
    corrupt(&|v| {
        v.as_object_mut().unwrap().remove("rings");
    });

    // No countdown is represented by JSON null; a null field is accepted.
    let mut none = base.clone();
    none["countdown"] = Value::Null;
    let parsed: ScheduleList = serde_json::from_value(none).unwrap();
    assert_eq!(parsed.countdown, None);

    // An empty list also survives the round trip.
    let empty = ScheduleList::new();
    assert!(empty.is_empty());
    assert_eq!(empty.countdown, None);
    assert_eq!(empty.visible_rings().count(), 0);
    assert!(empty.countdown_ring().is_none());
    empty.validate().unwrap();
    let empty_text = serde_json::to_string(&empty).unwrap();
    assert_eq!(empty_text, "{\"rings\":[],\"countdown\":null}");
    assert_eq!(serde_json::from_str::<ScheduleList>(&empty_text).unwrap(), empty);
}

// ---- the local ring list ---------------------------------------------------

#[test]
fn add_seeds_view_from_the_document_without_displacing_a_countdown() {
    let mut list = ScheduleList::new();
    let index = list
        .add(custom_schedule("Alpha", "#A1B2C3", true, false))
        .unwrap();
    assert_eq!(index, 0);
    assert_eq!(list.rings[0].color, "#A1B2C3");
    assert_eq!(list.rings[0].thickness, DEFAULT_THICKNESS);
    assert!(list.rings[0].visible);
    assert_eq!(list.countdown, None, "document countdown=false seeds nothing");

    let second = list.add(custom_schedule("Beta", "#222222", true, true)).unwrap();
    assert_eq!(second, 1);
    assert_eq!(
        list.countdown,
        Some(1),
        "countdown=true seeds the selection when it is free"
    );
    let third = list.add(custom_schedule("Gamma", "#333333", true, true)).unwrap();
    assert_eq!(third, 2);
    assert_eq!(list.countdown, Some(1), "a new countdown never displaces the old one");
    let hidden = list.add(custom_schedule("Hidden", "#444444", false, true)).unwrap();
    assert_eq!(hidden, 3);
    assert!(!list.rings[3].visible, "enabled=false seeds hidden");
    assert_eq!(list.countdown, Some(1));
    list.validate().unwrap();

    let mut fresh = ScheduleList::new();
    assert_eq!(fresh.add(custom_schedule("OnlyHidden", "#444444", false, true)).unwrap(), 0);
    assert_eq!(fresh.countdown, None, "a hidden ring cannot seed the countdown");
    assert_eq!(
        fresh.add(custom_schedule("Visible", "#555555", true, true)).unwrap(),
        1
    );
    assert_eq!(fresh.countdown, Some(1));

    // A rejected schedule leaves the list byte-for-byte unchanged.
    let mut list = three();
    let before = list.clone();
    let mut invalid = schedule_with("Broken");
    invalid.week[0] = vec![[0, 60], [30, 90]];
    let error = list.add(invalid).unwrap_err();
    assert_eq!(error.path, "week[0][1]");
    assert_eq!(list, before);
}

fn schedule_with(name: &str) -> Schedule {
    let mut schedule = Schedule::deepseek();
    schedule.name = name.to_owned();
    schedule
}

#[test]
fn visibility_and_countdown_invariants_are_enforced() {
    let mut list = three();
    list.set_countdown(Some(1)).unwrap();
    assert_eq!(list.countdown, Some(1));
    assert_eq!(
        list.countdown_ring().map(|ring| ring.schedule.name.as_str()),
        Some("B")
    );

    assert!(list.set_visible(1, false));
    assert_eq!(list.countdown, None, "hiding the countdown ring clears it");
    assert_eq!(list.visible_rings().map(|ring| ring.schedule.name.as_str()).collect::<Vec<_>>(), vec!["A", "C"]);
    assert_eq!(list.countdown_ring(), None);
    list.validate().unwrap();

    assert!(list.set_visible(1, true));
    assert_eq!(list.countdown, None, "showing again does not auto-select");
    assert!(list.set_countdown(Some(1)).is_ok());
    assert_eq!(list.countdown, Some(1));

    assert_eq!(
        list.set_countdown(Some(0)).unwrap(),
        (),
        "a visible ring can replace the selection"
    );
    assert_eq!(list.countdown, Some(0));
    list.set_countdown(None).unwrap();
    assert_eq!(list.countdown, None);
    assert_eq!(list.countdown_ring(), None);

    list.set_visible(0, false);
    let error = list.set_countdown(Some(0)).unwrap_err();
    assert_eq!(error.path, "countdown");
    assert!(error.message.contains("hidden"), "{}", error.message);
    assert_eq!(list.countdown, None);
    let error = list.set_countdown(Some(99)).unwrap_err();
    assert_eq!(error.path, "countdown");
    assert!(error.message.contains("out of range"), "{}", error.message);

    assert!(!list.set_visible(99, true));
    list.set_countdown(Some(2)).unwrap();
    let mut snapshot = list.clone();
    snapshot.countdown = Some(0); // invalid: ring 0 is hidden
    let error = snapshot.validate().unwrap_err();
    assert_eq!(error.path, "countdown");
    assert!(error.message.contains("hidden"), "{}", error.message);
    snapshot.countdown = Some(99);
    assert_eq!(snapshot.validate().unwrap_err().path, "countdown");
    snapshot.countdown = Some(2);
    snapshot.validate().unwrap();
}

#[test]
fn color_thickness_and_index_errors_do_not_change_the_list() {
    let mut list = ScheduleList::starter();
    for color in ["#000000", "#FFFFFF", "#a1B2c3", "#328260"] {
        list.set_color(0, color).unwrap();
        assert_eq!(list.rings[0].color, color, "case is preserved");
    }
    let before = list.clone();
    for bad in ["", "red", "#12345", "#1234567", "#GGGGGG", "123456"] {
        let error = list.set_color(0, bad).unwrap_err();
        assert_eq!(error.path, "rings[0].color");
        assert_eq!(list, before);
    }
    assert_eq!(list.set_color(9, "#123456").unwrap_err().path, "rings[9]");

    for thickness in [1, 4, 8, 16] {
        list.set_thickness(0, thickness).unwrap();
        assert_eq!(list.rings[0].thickness, thickness);
    }
    let before = list.clone();
    for bad in [0u8, 17, 255] {
        let error = list.set_thickness(0, bad).unwrap_err();
        assert_eq!(error.path, "rings[0].thickness");
        assert_eq!(list, before);
    }
    assert_eq!(list.set_thickness(9, 4).unwrap_err().path, "rings[9]");
    list.validate().unwrap();

    // Direct field mutation is caught by validate() and by stored-list deserialize.
    let mut broken = list.clone();
    broken.rings[0].thickness = 0;
    assert_eq!(broken.validate().unwrap_err().path, "rings[0].thickness");
    let mut broken = list.clone();
    broken.rings[0].color = "red".to_owned();
    assert_eq!(broken.validate().unwrap_err().path, "rings[0].color");
    let mut broken = list.clone();
    broken.rings[0].schedule.week[0] = vec![[90, 60]];
    let error = broken.validate().unwrap_err();
    assert_eq!(error.path, "rings[0].schedule.week[0][0]");
    let text = serde_json::to_string(&broken).unwrap();
    assert!(serde_json::from_str::<ScheduleList>(&text).is_err());
}

#[test]
fn order_moves_countdown_with_its_ring_and_top_is_list_index_zero() {
    let mut list = three();
    list.set_countdown(Some(0)).unwrap();
    assert_eq!(names(&list), vec!["A", "B", "C"]);
    assert_eq!(
        list.visible_rings().map(|ring| ring.schedule.name.as_str()).collect::<Vec<_>>(),
        vec!["A", "B", "C"],
        "visible_rings follows list order: index 0 is the top (outer) ring"
    );

    assert!(list.move_down(0));
    assert_eq!(names(&list), vec!["B", "A", "C"]);
    assert_eq!(list.countdown, Some(1), "the countdown follows A");
    assert!(list.move_down(1));
    assert_eq!(names(&list), vec!["B", "C", "A"]);
    assert_eq!(list.countdown, Some(2));
    assert!(!list.move_down(2), "bottom cannot move down");
    assert_eq!(list.countdown, Some(2));
    assert!(list.move_up(2));
    assert_eq!(names(&list), vec!["B", "A", "C"]);
    assert_eq!(list.countdown, Some(1));
    assert!(list.move_up(1));
    assert_eq!(names(&list), vec!["A", "B", "C"]);
    assert_eq!(list.countdown, Some(0), "moving A up moves its countdown with it");

    // Moving a ring that is not the countdown leaves the selected index alone.
    let mut list = three();
    list.set_countdown(Some(2)).unwrap();
    assert!(list.move_up(1));
    assert_eq!(names(&list), vec!["B", "A", "C"]);
    assert_eq!(list.countdown, Some(2));
    assert!(list.move_down(0));
    assert_eq!(names(&list), vec!["A", "B", "C"]);
    assert_eq!(list.countdown, Some(2));
    assert!(list.move_up(2));
    assert_eq!(names(&list), vec!["A", "C", "B"]);
    assert_eq!(list.countdown, Some(1));

    assert!(!list.move_up(0));
    assert!(!list.move_up(99));
    assert!(!list.move_down(99));
    assert_eq!(names(&list), vec!["A", "C", "B"]);
    list.validate().unwrap();

    // Hidden rings keep their list position but drop out of visible order.
    list.set_visible(1, false);
    assert_eq!(list.countdown, None, "hiding the countdown ring clears it");
    assert_eq!(
        list.visible_rings().map(|ring| ring.schedule.name.as_str()).collect::<Vec<_>>(),
        vec!["A", "B"]
    );
}

#[test]
fn remove_clears_or_shifts_countdown_and_can_reach_zero() {
    let mut list = three();
    list.set_countdown(Some(2)).unwrap();
    let removed = list.remove(0).unwrap();
    assert_eq!(removed.schedule.name, "A");
    assert_eq!(names(&list), vec!["B", "C"]);
    assert_eq!(list.countdown, Some(1), "index shifts after removing an earlier ring");
    let removed = list.remove(1).unwrap();
    assert_eq!(removed.schedule.name, "C");
    assert_eq!(names(&list), vec!["B"]);
    assert_eq!(list.countdown, None, "removing the countdown ring clears it");
    let removed = list.remove(0).unwrap();
    assert_eq!(removed.schedule.name, "B");
    assert!(list.is_empty());
    assert_eq!(list.countdown, None);
    list.validate().unwrap();
    assert!(list.remove(0).is_none());
    assert!(list.remove(99).is_none());

    let mut list = three();
    list.set_countdown(Some(1)).unwrap();
    list.remove(0).unwrap();
    assert_eq!(names(&list), vec!["B", "C"]);
    assert_eq!(list.countdown, Some(0));

    let mut list = three();
    list.set_countdown(Some(0)).unwrap();
    list.remove(2).unwrap();
    assert_eq!(list.countdown, Some(0), "removal after the selection keeps its index");

    let mut list = three();
    list.set_visible(1, false);
    list.set_countdown(Some(2)).unwrap();
    list.remove(1).unwrap();
    assert_eq!(list.countdown, Some(1), "removing a hidden ring before the countdown shifts it");
    list.validate().unwrap();
}

#[test]
fn replace_keeps_local_appearance_and_rejects_bad_input_atomically() {
    let mut list = three();
    list.set_color(1, "#abcdef").unwrap();
    list.set_thickness(1, 7).unwrap();
    list.set_countdown(Some(1)).unwrap();
    assert!(list.rings[1].visible);

    let replacement = custom_schedule("B2", "#111111", false, false);
    list.replace(1, replacement.clone()).unwrap();
    assert_eq!(list.rings[1].schedule, replacement);
    assert_eq!(list.rings[1].schedule.name, "B2");
    assert_eq!(list.rings[1].color, "#abcdef", "local color is kept");
    assert_eq!(list.rings[1].thickness, 7, "local thickness is kept");
    assert!(list.rings[1].visible, "local visibility is kept, not the new enabled");
    assert_eq!(list.countdown, Some(1), "countdown membership is kept");
    assert_eq!(list.rings.len(), 3);
    assert_eq!(list.rings[0].schedule.name, "A");
    assert_eq!(list.rings[2].schedule.name, "C");

    // Replacing a hidden ring keeps it hidden, even if the new document says enabled.
    list.set_visible(0, false);
    list.replace(0, custom_schedule("A2", "#999999", true, true)).unwrap();
    assert!(!list.rings[0].visible);
    assert_eq!(list.rings[0].color, "#111111");
    assert_eq!(list.countdown, Some(1));

    let snapshot = list.clone();
    let mut invalid = replacement.clone();
    invalid.version = 2;
    assert!(list.replace(1, invalid).is_err());
    assert!(list.replace(99, replacement).is_err());
    assert_eq!(list, snapshot, "a failed replace changes nothing");
    list.validate().unwrap();
}

#[test]
fn list_serde_round_trip_after_edits_and_zero_ring_state() {
    let mut list = three();
    list.set_thickness(0, 1).unwrap();
    list.set_thickness(2, 8).unwrap();
    list.set_color(0, "#AbCdEf").unwrap();
    list.set_visible(1, false);
    list.set_countdown(Some(2)).unwrap();

    let saved = serde_json::to_string(&list).unwrap();
    let restored: ScheduleList = serde_json::from_str(&saved).unwrap();
    assert_eq!(restored, list);
    restored.validate().unwrap();
    let value: Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(value["countdown"], 2);
    assert_eq!(value["rings"][0]["thickness"], 1);
    assert_eq!(value["rings"][0]["color"], "#AbCdEf");
    assert_eq!(value["rings"][1]["visible"], false);
    assert_eq!(value["rings"][0]["schedule"]["type"], "w-clock.schedule");
    assert_eq!(value["rings"][0]["schedule"]["timeZone"], "UTC");

    list.remove(2).unwrap();
    list.set_countdown(None).unwrap();
    let after: ScheduleList = serde_json::from_str(&serde_json::to_string(&list).unwrap()).unwrap();
    assert_eq!(after, list);
    assert_eq!(after.countdown, None);
    assert_eq!(after.rings[1].visible, false);
    assert_eq!(after.rings[0].thickness, 1);
}

#[test]
fn empty_list_is_a_valid_reachable_state() {
    let mut list = three();
    for _ in 0..3 {
        assert!(list.remove(0).is_some());
    }
    assert!(list.is_empty());
    assert_eq!(list.countdown, None);
    assert_eq!(list.visible_rings().count(), 0);
    assert!(list.countdown_ring().is_none());
    list.validate().unwrap();
    let mut restored: ScheduleList =
        serde_json::from_str(&serde_json::to_string(&list).unwrap()).unwrap();
    assert_eq!(restored, list);
    assert_eq!(restored.countdown, None);
    assert!(restored.rings.is_empty());
    assert!(restored.set_countdown(Some(0)).is_err());
    assert!(!restored.clone().move_up(0));
    assert!(!restored.clone().move_down(0));
}

#[test]
fn list_accepts_many_rings_without_a_fixed_limit() {
    let mut list = ScheduleList::new();
    for index in 0..64 {
        let name = format!("Ring {index}");
        assert_eq!(
            list.add(custom_schedule(&name, "#123456", true, false)).unwrap(),
            index
        );
        assert_eq!(list.rings[index].schedule.name, name);
    }
    assert_eq!(list.len(), 64);
    assert_eq!(list.visible_rings().count(), 64);
    list.set_thickness(63, 8).unwrap();
    list.set_countdown(Some(63)).unwrap();
    list.validate().unwrap();
    let restored: ScheduleList =
        serde_json::from_str(&serde_json::to_string(&list).unwrap()).unwrap();
    assert_eq!(restored, list);
    assert_eq!(restored.countdown_ring().unwrap().schedule.name, "Ring 63");
}

// ---- T-002: shared local-week projection, UTC -> local, countdown ----------

const UTC_ZONE: FixedLocalOffset = FixedLocalOffset(0);
const MSK_ZONE: FixedLocalOffset = FixedLocalOffset(180);

fn utc(year: u16, month: u8, day: u8, hour: u16, minute: u16) -> i64 {
    i64::from(date(year, month, day).ordinal()) * 1_440
        + i64::from(hour) * 60
        + i64::from(minute)
}

fn assert_week_segments(segments: &[(u16, u16)]) {
    let mut previous_end: Option<u16> = None;
    for &(start, end) in segments {
        assert!(start < end, "empty segment [{start}, {end})");
        assert!(end <= MINUTES_PER_WEEK, "segment [{start}, {end}) exceeds the week");
        if let Some(previous_end) = previous_end {
            assert!(
                start > previous_end,
                "segments must be sorted, disjoint and merged: {segments:?}"
            );
        }
        previous_end = Some(end);
    }
}

fn plain_value(week: Value) -> Value {
    let mut value = deepseek_value();
    value["name"] = json!("T-002 fixture");
    value["timeZone"] = json!("UTC");
    value["week"] = week;
    value["holiday"] = json!([]);
    value["workday"] = json!([]);
    value["exceptions"] = json!([]);
    value["calendar"] = json!({
        "country": "NONE",
        "years": [],
        "holidays": [],
        "workdays": [],
        "useWorkdays": false
    });
    value
}

fn plain_schedule(time_zone: &str, week: Value) -> Schedule {
    let mut value = plain_value(week);
    value["timeZone"] = json!(time_zone);
    parse_value(&value).expect("valid T-002 schedule")
}

fn full_week() -> Value {
    json!([
        [[0, 1440]], [[0, 1440]], [[0, 1440]], [[0, 1440]],
        [[0, 1440]], [[0, 1440]], [[0, 1440]]
    ])
}

fn empty_week() -> Value {
    json!([[], [], [], [], [], [], []])
}

/// A test zone with one spring-forward gap and one fall-back repeat:
/// +60 standard, +120 from 2026-03-29 01:00Z to 2026-10-25 01:00Z.
struct DstTestZone;

impl LocalOffset for DstTestZone {
    fn offset_minutes_at(&self, utc_minute: i64) -> i32 {
        let spring = utc(2026, 3, 29, 1, 0);
        let autumn = utc(2026, 10, 25, 1, 0);
        if (spring..autumn).contains(&utc_minute) {
            120
        } else {
            60
        }
    }
}

#[test]
fn t002_week_projection_deepseek_ordinary_week_is_133_hours() {
    let schedule = Schedule::deepseek();
    let monday = date(2026, 1, 12);
    assert_eq!(monday.weekday(), 0);
    assert_eq!(week_monday(date(2026, 1, 18)), monday);
    assert_eq!(week_monday(monday), monday);

    let projection = project_week(&schedule, monday, &UTC_ZONE);
    assert_eq!(projection.monday, monday);
    assert!(projection.warning.is_empty());
    assert_eq!(projection.warning_message(), None);
    assert_eq!(projection.active_minutes(), 133 * 60);
    assert_eq!(projection.active_minutes(), 7_980);
    assert_week_segments(&projection.segments);
    assert_eq!(projection.segments.first(), Some(&(0, 60)));

    let moscow_dial = project_week(&schedule, monday, &MSK_ZONE);
    assert_eq!(moscow_dial.active_minutes(), 7_980);
    assert_week_segments(&moscow_dial.segments);
    assert_ne!(moscow_dial.segments, projection.segments);
}

#[test]
fn t002_countdown_deepseek_25_december_2026_is_63_hours() {
    let schedule = Schedule::deepseek();
    let now = utc(2026, 12, 25, 10, 0); // 13:00 MSK, Friday
    assert_eq!(
        local_datetime_at(now, &MSK_ZONE),
        LocalDateTime {
            date: date(2026, 12, 25),
            minute_of_day: 13 * 60
        }
    );

    let state = countdown(&schedule, now);
    assert!(state.active);
    assert_eq!(state.until, Some(63 * 60));
    assert_eq!(state.until, Some(3_780));
    assert_eq!(state.next_change_utc_minute, Some(now + 3_780));
    assert_eq!(state.reason, RuleReason::Ordinary);
    assert_eq!(state.reason.label(), "Обычный день");

    let before = countdown(&schedule, now - 1);
    assert!(!before.active);
    assert_eq!(before.until, Some(1));

    let after = countdown(&schedule, now + 3_780);
    assert!(!after.active);
    assert_eq!(after.until, Some(180));
}

#[test]
fn t002_rule_precedence_exception_then_holiday_then_workday_then_week() {
    let schedule = Schedule::deepseek();
    let rules = ScheduleRules::new(&schedule);
    let holiday = rules.day_rule(date(2026, 10, 1));
    assert_eq!(holiday.reason, RuleReason::Holiday);
    assert_eq!(holiday.intervals.to_vec(), vec![[0, 1440]]);
    assert_eq!(holiday.reason.label(), "Праздник");

    // useWorkdays=false: a listed workday transfer does not change Saturday.
    assert_eq!(
        rules.day_rule(date(2026, 10, 10)).reason,
        RuleReason::Ordinary
    );
    assert_eq!(
        rules.day_rule(date(2026, 10, 10)).intervals.to_vec(),
        vec![[0, 1440]]
    );

    let mut value = deepseek_value();
    value["calendar"]["useWorkdays"] = json!(true);
    let workdays_on = parse_value(&value).expect("valid useWorkdays=true");
    let work_rules = ScheduleRules::new(&workdays_on);
    let transfer = work_rules.day_rule(date(2026, 10, 10));
    assert_eq!(transfer.reason, RuleReason::Workday);
    assert_eq!(
        transfer.intervals.to_vec(),
        vec![[0, 60], [240, 360], [600, 1440]]
    );
    assert_eq!(transfer.reason.label(), "Рабочий перенос");

    let mut value = deepseek_value();
    value["calendar"]["useWorkdays"] = json!(true);
    value["exceptions"] = json!([
        {"from": "2026-10-01", "to": "2026-10-01", "intervals": [[100, 200]]},
        {"from": "2026-10-10", "to": "2026-10-10", "intervals": []}
    ]);
    let excepted = parse_value(&value).expect("valid exceptions");
    let except_rules = ScheduleRules::new(&excepted);
    let oct1 = except_rules.day_rule(date(2026, 10, 1));
    assert_eq!(oct1.reason, RuleReason::Exception);
    assert_eq!(oct1.intervals.to_vec(), vec![[100, 200]]);
    assert_eq!(oct1.reason.label(), "Исключение");
    let oct10 = except_rules.day_rule(date(2026, 10, 10));
    assert_eq!(oct10.reason, RuleReason::Exception);
    assert!(oct10.intervals.is_empty());

    // A date in both lists is a holiday: holiday precedes workday.
    let mut value = deepseek_value();
    value["calendar"]["useWorkdays"] = json!(true);
    value["calendar"]["holidays"]
        .as_array_mut()
        .unwrap()
        .push(json!("2026-10-10"));
    let both = parse_value(&value).expect("valid overlapping holiday/workday lists");
    assert_eq!(
        ScheduleRules::new(&both)
            .day_rule(date(2026, 10, 10))
            .reason,
        RuleReason::Holiday
    );
}

#[test]
fn t002_projection_shifts_schedule_zones_onto_shared_local_week() {
    let monday = date(2026, 1, 5);
    let week = json!([[[0, 60]], [], [], [], [], [], []]);

    let moscow_schedule = plain_schedule("Europe/Moscow", week.clone());
    assert_eq!(
        project_week(&moscow_schedule, monday, &MSK_ZONE).segments,
        vec![(0, 60)]
    );

    let utc_schedule = plain_schedule("UTC", week.clone());
    let utc_projection = project_week(&utc_schedule, monday, &MSK_ZONE);
    assert_eq!(utc_projection.segments, vec![(180, 240)]);
    assert_eq!(utc_projection.monday, monday);

    let shanghai_schedule = plain_schedule("Asia/Shanghai", week);
    assert_eq!(
        project_week(&shanghai_schedule, monday, &MSK_ZONE).segments,
        vec![(9780, 9840)]
    );

    let rules = ScheduleRules::new(&utc_schedule);
    let monday_start = utc(2026, 1, 4, 21, 0); // Monday 00:00 MSK
    assert!(!rules.is_active_at_utc_minute(monday_start));
    assert_eq!(rules.countdown(monday_start).until, Some(180));
    assert!(rules.is_active_at_utc_minute(monday_start + 180));
    assert_eq!(rules.countdown(monday_start + 180).until, Some(60));
    assert_eq!(rules.countdown(monday_start + 240).until, Some(10020));
}

#[test]
fn t002_week_seam_and_adjacent_intervals_merge_without_losing_countdown() {
    let seam = plain_schedule(
        "UTC",
        json!([[[0, 60]], [], [], [], [], [], [[1380, 1440]]]),
    );
    let monday = date(2026, 1, 5);
    let projection = project_week(&seam, monday, &UTC_ZONE);
    assert_eq!(projection.segments, vec![(0, 60), (10020, 10080)]);
    assert_eq!(projection.active_minutes(), 120);
    assert_week_segments(&projection.segments);

    let rules = ScheduleRules::new(&seam);
    assert_eq!(
        rules.countdown(utc(2026, 1, 11, 23, 30)).until,
        Some(90)
    );
    assert_eq!(
        rules.countdown(utc(2026, 1, 11, 23, 59)).until,
        Some(61)
    );
    let monday_00 = rules.countdown(utc(2026, 1, 12, 0, 0));
    assert!(monday_00.active);
    assert_eq!(monday_00.until, Some(60));
    let monday_01 = rules.countdown(utc(2026, 1, 12, 1, 0));
    assert!(!monday_01.active);
    assert_eq!(monday_01.until, Some(9960));
    assert_eq!(
        monday_01.next_change_utc_minute,
        Some(utc(2026, 1, 18, 23, 0))
    );

    // Adjacent intervals in one day are merged into one segment.
    let adjacent = plain_schedule(
        "UTC",
        json!([[[0, 30], [30, 60]], [], [], [], [], [], []]),
    );
    assert_eq!(
        project_week(&adjacent, monday, &UTC_ZONE).segments,
        vec![(0, 60)]
    );
}

#[test]
fn t002_year_seams_warn_about_missing_and_out_of_range_years() {
    let schedule = Schedule::deepseek();
    let crossing = project_week(&schedule, date(2026, 12, 28), &UTC_ZONE);
    assert!(crossing.warning.is_empty());
    assert_eq!(crossing.warning_message(), None);
    assert_eq!(crossing.active_minutes(), 8400);
    let rules = ScheduleRules::new(&schedule);
    assert_eq!(
        rules.day_rule(date(2026, 12, 28)).reason,
        RuleReason::Ordinary
    );
    assert_eq!(
        rules.day_rule(date(2027, 1, 1)).reason,
        RuleReason::Holiday
    );
    assert_eq!(
        rules.day_rule(date(2027, 1, 4)).reason,
        RuleReason::Ordinary
    );

    let missing = project_week(&schedule, date(2027, 12, 27), &UTC_ZONE);
    assert_eq!(missing.warning.missing_years, vec![2028]);
    assert!(missing.warning.out_of_range_years.is_empty());
    assert_eq!(missing.warning.covered_years, vec![2026, 2027]);
    assert_eq!(
        missing.warning_message().as_deref(),
        Some("Год 2028 вне покрытия календаря (покрыты: 2026, 2027).")
    );
    assert_eq!(missing.active_minutes(), 7980);
    assert_week_segments(&missing.segments);

    let old = project_week(&schedule, date(2019, 12, 30), &UTC_ZONE);
    assert_eq!(old.warning.missing_years, vec![2019, 2020]);
    assert_eq!(old.warning.out_of_range_years, vec![2019]);
    assert_eq!(
        old.warning_message().as_deref(),
        Some("Годы 2019, 2020 вне покрытия календаря (покрыты: 2026, 2027). Год 2019 вне поддерживаемого диапазона 2020–2099.")
    );
    assert_eq!(
        old.active_minutes(),
        7980,
        "no invented holidays outside the calendar coverage"
    );

    // country=NONE with empty years is the explicit no-calendar mode: no coverage warning.
    let mut value = deepseek_value();
    value["calendar"] = json!({
        "country": "NONE", "years": [], "holidays": [], "workdays": [], "useWorkdays": false
    });
    let none = parse_value(&value).expect("valid NONE calendar");
    let uncoupled = project_week(&none, date(2027, 12, 27), &UTC_ZONE);
    assert!(uncoupled.warning.is_empty());
    assert_eq!(uncoupled.warning_message(), None);

    // NONE with non-empty years still warns about the uncovered neighbour.
    let mut value = deepseek_value();
    value["calendar"] = json!({
        "country": "NONE", "years": [2026], "holidays": [], "workdays": [], "useWorkdays": false
    });
    let none_with_year = parse_value(&value).expect("valid NONE calendar with a year");
    let warned = project_week(&none_with_year, date(2027, 12, 27), &UTC_ZONE);
    assert_eq!(warned.warning.missing_years, vec![2027, 2028]);
    assert_eq!(warned.warning.covered_years, vec![2026]);
}

#[test]
fn t002_dst_spring_forward_gap_is_empty_and_uses_real_elapsed_minutes() {
    let spring = utc(2026, 3, 29, 1, 0);
    let before = local_datetime_at(spring - 1, &DstTestZone);
    assert_eq!(before.date, date(2026, 3, 29));
    assert_eq!(before.minute_of_day, 119);
    assert_eq!((before.hour(), before.minute()), (1, 59));
    let after = local_datetime_at(spring, &DstTestZone);
    assert_eq!(after.date, date(2026, 3, 29));
    assert_eq!(after.minute_of_day, 180);
    assert_eq!((after.hour(), after.minute()), (3, 0));
    for utc_minute in (spring - 180)..=(spring + 180) {
        let local = local_datetime_at(utc_minute, &DstTestZone);
        assert!(
            !(local.date == date(2026, 3, 29) && (120..180).contains(&local.minute_of_day)),
            "local 02:xx must not exist: {local:?}"
        );
    }

    let all_day = plain_schedule("UTC", full_week());
    let monday = date(2026, 3, 23);
    let projection = project_week(&all_day, monday, &DstTestZone);
    assert_eq!(projection.segments, vec![(0, 8760), (8820, 10080)]);
    assert_eq!(projection.active_minutes(), 10020);
    assert_eq!(
        projection.active_minutes(),
        u32::from(MINUTES_PER_WEEK) - 60
    );
    assert_week_segments(&projection.segments);

    let spring_sunday = plain_schedule(
        "UTC",
        json!([[], [], [], [], [], [], [[120, 180]]]),
    );
    let sunday_projection = project_week(&spring_sunday, monday, &DstTestZone);
    assert_eq!(sunday_projection.segments, vec![(8880, 8940)]);

    let now = utc(2026, 3, 29, 0, 30);
    let state = countdown(&spring_sunday, now);
    assert!(!state.active);
    assert_eq!(state.until, Some(90));
    let local_now = local_datetime_at(now, &DstTestZone);
    let local_change = local_datetime_at(now + 90, &DstTestZone);
    assert_eq!(local_now.minute_of_week(), 8730);
    assert_eq!(local_change.minute_of_week(), 8880);
    assert_eq!(
        local_change.minute_of_week() - local_now.minute_of_week(),
        150
    );
    assert_eq!(state.until, Some(90), "real duration ignores the 60-minute gap");
    assert!(countdown(&spring_sunday, now + 90).active);
    assert_eq!(countdown(&spring_sunday, now + 90).until, Some(60));
}

#[test]
fn t002_dst_fall_back_repeats_merge_and_countdown_uses_real_minutes() {
    let autumn = utc(2026, 10, 25, 1, 0);
    let first = local_datetime_at(autumn - 60, &DstTestZone);
    let second = local_datetime_at(autumn, &DstTestZone);
    assert_eq!(first, second);
    assert_eq!(first.date, date(2026, 10, 25));
    assert_eq!(first.minute_of_day, 120);
    assert_eq!(first.minute_of_week(), 8760);

    let monday = date(2026, 10, 19);
    let both = plain_schedule("UTC", json!([[], [], [], [], [], [], [[0, 120]]]));
    let both_projection = project_week(&both, monday, &DstTestZone);
    assert_eq!(both_projection.segments, vec![(8760, 8820)]);
    assert_eq!(
        both_projection.active_minutes(),
        60,
        "two real occurrences share one dial minute"
    );

    let first_only = plain_schedule("UTC", json!([[], [], [], [], [], [], [[0, 60]]]));
    let second_only = plain_schedule("UTC", json!([[], [], [], [], [], [], [[60, 120]]]));
    assert_eq!(
        project_week(&first_only, monday, &DstTestZone).segments,
        vec![(8760, 8820)]
    );
    assert_eq!(
        project_week(&second_only, monday, &DstTestZone).segments,
        vec![(8760, 8820)]
    );

    let now = autumn - 30; // local 02:30 during the first occurrence
    let state = countdown(&both, now);
    assert!(state.active);
    assert_eq!(state.until, Some(90));
    let local_now = local_datetime_at(now, &DstTestZone);
    let local_change = local_datetime_at(now + 90, &DstTestZone);
    assert_eq!(local_now.minute_of_week(), 8790);
    assert_eq!(local_change.minute_of_week(), 8820);
    assert_eq!(
        local_change.minute_of_week() - local_now.minute_of_week(),
        30
    );
    assert_eq!(state.until, Some(90), "real duration spans the repeated hour");

    let repeated = countdown(&both, autumn);
    assert!(repeated.active);
    assert_eq!(repeated.until, Some(60));
    assert!(!countdown(&both, now + 90).active);
}

#[test]
fn t002_countdown_searches_past_the_week_and_reports_no_next_change() {
    let only_sunday = plain_schedule(
        "UTC",
        json!([[], [], [], [], [], [], [[600, 660]]]),
    );
    let monday = date(2026, 1, 5);
    let projection = project_week(&only_sunday, monday, &UTC_ZONE);
    assert_eq!(projection.segments, vec![(9240, 9300)]);

    let rules = ScheduleRules::new(&only_sunday);
    let monday_start = utc(2026, 1, 5, 0, 0);
    let state = rules.countdown(monday_start);
    assert!(!state.active);
    assert_eq!(state.until, Some(9240));
    assert_eq!(
        state.next_change_utc_minute,
        Some(utc(2026, 1, 11, 10, 0))
    );
    let inside = rules.countdown(utc(2026, 1, 11, 10, 30));
    assert!(inside.active);
    assert_eq!(inside.until, Some(30));
    let after = rules.countdown(utc(2026, 1, 11, 11, 0));
    assert!(!after.active);
    assert_eq!(after.until, Some(10020));
    assert_eq!(
        after.next_change_utc_minute,
        Some(utc(2026, 1, 18, 10, 0))
    );

    let mut value = plain_value(json!([[], [], [], [], [], [], [[600, 660]]]));
    value["exceptions"] = json!([
        {"from": "2026-01-11", "to": "2026-01-11", "intervals": []}
    ]);
    let cancelled = parse_value(&value).expect("valid cancelled Sunday");
    let cancelled_rules = ScheduleRules::new(&cancelled);
    let late = cancelled_rules.countdown(monday_start);
    assert!(!late.active);
    assert_eq!(late.until, Some(19320), "next Sunday is past one whole week");
    assert_eq!(
        late.next_change_utc_minute,
        Some(utc(2026, 1, 18, 10, 0))
    );
    assert_eq!(
        project_week(&cancelled, monday, &UTC_ZONE).segments,
        Vec::new()
    );

    let always = plain_schedule("UTC", full_week());
    let forever = countdown(&always, utc(2026, 1, 15, 12, 0));
    assert!(forever.active);
    assert_eq!(forever.until, None);
    assert_eq!(forever.next_change_utc_minute, None);
    assert_eq!(forever.reason, RuleReason::Ordinary);

    let never = plain_schedule("UTC", empty_week());
    let absent = countdown(&never, utc(2026, 1, 15, 12, 0));
    assert!(!absent.active);
    assert_eq!(absent.until, None);
    assert_eq!(absent.next_change_utc_minute, None);
    assert_eq!(absent.reason, RuleReason::Ordinary);
    assert_eq!(project_week(&never, monday, &UTC_ZONE).segments, Vec::new());
}

#[test]
fn t002_schedule_list_projects_all_rings_for_one_local_monday() {
    let mut list = ScheduleList::new();
    list.add(plain_schedule("UTC", json!([[[0, 60]], [], [], [], [], [], []])))
        .unwrap();
    list.add(plain_schedule(
        "Asia/Shanghai",
        json!([[[0, 60]], [], [], [], [], [], []]),
    ))
    .unwrap();
    let monday = date(2026, 1, 5);
    let projections = list.week_projections(monday, &MSK_ZONE);
    assert_eq!(projections.len(), 2);
    assert_eq!(projections[0].monday, monday);
    assert_eq!(projections[1].monday, monday);
    assert_eq!(projections[0].segments, vec![(180, 240)]);
    assert_eq!(projections[1].segments, vec![(9780, 9840)]);

    // Hidden rings still keep their slot in the same projection vector.
    assert!(list.set_visible(1, false));
    let after_hide = list.week_projections(monday, &MSK_ZONE);
    assert_eq!(after_hide.len(), list.len());
    assert_eq!(after_hide[1].segments, projections[1].segments);
    assert_eq!(list.visible_rings().count(), 1);
}

#[test]
fn t002_date_from_ordinal_round_trips_for_civil_calendar() {
    for (year, month, day) in [
        (1970, 1, 1),
        (2000, 2, 29),
        (2019, 12, 30),
        (2024, 2, 29),
        (2026, 12, 31),
        (2099, 12, 31),
        (9999, 12, 31),
    ] {
        let date_value = date(year, month, day);
        assert_eq!(Date::from_ordinal(date_value.ordinal()), Some(date_value));
        let previous = Date::from_ordinal(date_value.ordinal() - 1).unwrap();
        assert_eq!(previous.ordinal(), date_value.ordinal() - 1);
        assert_eq!((previous.weekday() + 1) % 7, date_value.weekday());
    }
    assert_eq!(Date::from_ordinal(0), Some(date(1970, 1, 1)));
    assert_eq!(Date::from_ordinal(-1), Some(date(1969, 12, 31)));
    assert_eq!(Date::from_ordinal(-1).unwrap().weekday(), 2);
    assert_eq!(Date::from_ordinal(i32::MAX), None);
    assert_eq!(Date::from_ordinal(i32::MIN), None);
}

#[test]
fn t002_epoch_units_are_unix_days_and_minutes() {
    assert_eq!(date(1970, 1, 1).ordinal(), 0);
    assert_eq!(utc(1970, 1, 1, 0, 0), 0);
    assert_eq!(utc(1970, 1, 2, 0, 0), 1_440);

    let epoch = local_datetime_at(0, &UTC_ZONE);
    assert_eq!(epoch.date, date(1970, 1, 1));
    assert_eq!(epoch.minute_of_day, 0);
    assert_eq!(epoch.minute_of_week(), 3 * 1_440); // Thursday, Monday = 0
    assert_eq!(week_monday(date(1970, 1, 1)), date(1969, 12, 29));

    let moscow = local_datetime_at(0, &FixedLocalOffset(180));
    assert_eq!(moscow.date, date(1970, 1, 1));
    assert_eq!(moscow.minute_of_day, 180);
    assert_eq!(moscow.minute_of_week(), 3 * 1_440 + 180);

    let before_epoch = local_datetime_at(-1, &UTC_ZONE);
    assert_eq!(before_epoch.date, date(1969, 12, 31));
    assert_eq!(before_epoch.minute_of_day, 1_439);
}

#[cfg(windows)]
#[test]
fn t002_windows_system_offset_converts_and_projects_without_panicking() {
    use w_clock::schedule::SystemLocalOffset;

    let system = SystemLocalOffset::current();
    assert!(!system.failed());
    let utc_minute = utc(2026, 1, 15, 12, 0);
    let local = local_datetime_at(utc_minute, &system);
    let offset = system.offset_minutes_at(utc_minute);
    let local_minute = i64::from(local.date.ordinal()) * 1_440
        + i64::from(local.minute_of_day);
    assert_eq!(local_minute - utc_minute, i64::from(offset));
    assert!(local.minute_of_day < 1440);
    assert!(offset.abs() <= 14 * 60);
    assert!(!system.failed());

    let projection = project_week(&Schedule::deepseek(), date(2026, 1, 12), &system);
    assert_week_segments(&projection.segments);
    assert!(projection.active_minutes() > 0);
    assert!(projection.active_minutes() <= u32::from(MINUTES_PER_WEEK));
    assert!(!system.failed());

    // An out-of-calendar lookup must use the supplied fallback and raise the
    // warning flag rather than panic or abort in the UI callback.
    let fallback = SystemLocalOffset::new(240);
    assert_eq!(fallback.fallback_minutes(), 240);
    assert!(!fallback.failed());
    let fallback_offset = fallback.offset_minutes_at(utc_minute);
    assert!(fallback_offset.abs() <= 14 * 60);
    assert!(!fallback.failed());

    let far = i64::MAX / 2;
    assert_eq!(fallback.offset_minutes_at(far), 240);
    assert!(fallback.failed());
    assert!(fallback.take_failure());
    assert!(!fallback.failed());
    assert!(!fallback.take_failure());

    let cloned = fallback.clone();
    assert_eq!(cloned.fallback_minutes(), 240);
    assert!(!cloned.failed());
}




