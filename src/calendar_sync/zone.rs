//! M-CALENDAR-SYNC: one verified Windows -> IANA calendar week for the calendar projection.
//!
//! The Windows dynamic time zone name is mapped to an IANA identifier by the
//! system ICU (loaded explicitly from System32), then chrono-tz builds the real
//! UTC boundaries of the local Monday week.  The week is compared with the
//! Windows rules through SystemTimeToTzSpecificLocalTimeEx.  Any failure hides
//! only the calendar projection: the result type never carries a stale offset,
//! and callers keep the original schedule projection untouched.

// START_MODULE_CONTRACT
//   PURPOSE: Bind the Windows dynamic time zone to a verified IANA CalendarWeek for the calendar projection.
//   SCOPE: GetDynamicTimeZoneInformation, system32-only ICU ucal_getTimeZoneIDForWindowsID, chrono-tz CalendarWeek, weekly offset/transition verification against SystemTimeToTzSpecificLocalTimeEx; no UI, network, storage or clock reads.
//   DEPENDS: M-CALENDAR
//   LINKS: M-CALENDAR-SYNC, V-M-CALENDAR-SYNC, M-CALENDAR, V-M-CALENDAR
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   WindowsZoneKey - Windows TimeZoneKeyName, DST-disabled flag and rule signature observed for one frame.
//   WindowsTimeZoneProbe / SystemWindowsZone - Windows zone identity and UTC offset lookup seam.
//   windows_id_to_iana - map a Windows zone name with the system ICU from System32 (world region).
//   CalendarZone - verified IANA zone and real UTC week boundaries, with an opaque version.
//   CalendarZoneState - Ok(CalendarZone) or an explained ZoneUnavailable; no offset on failure.
//   CalendarZoneCache - interior-mutable cache: full verification only when the Windows zone or Monday changed.
// END_MODULE_MAP

use std::cell::RefCell;
use std::fmt;
use std::sync::OnceLock;

use chrono::{Offset, TimeZone, Utc};
use w_clock::schedule::Date as ScheduleDate;
use w_clock_calendar::{CalendarWeek, NaiveDate, Tz};

use windows_sys::Win32::Foundation::{GetLastError, SYSTEMTIME};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Time::{
    GetDynamicTimeZoneInformation, SystemTimeToTzSpecificLocalTimeEx,
    DYNAMIC_TIME_ZONE_INFORMATION, TIME_ZONE_ID_INVALID,
};

/// Distance between Windows offset samples during the weekly verification.
/// The check runs only when the Windows zone or the local Monday changes.
const VERIFY_STEP_MINUTES: i64 = 15;
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Why the calendar projection is hidden.  The reason strings are safe to show:
/// they contain only zone names, numbers and the failing operation, never
/// account data, event titles or credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneUnavailableKind {
    /// GetDynamicTimeZoneInformation failed.
    WindowsZoneRead,
    /// Windows returned an empty TimeZoneKeyName.
    WindowsZoneNameEmpty,
    /// The System32 ICU library or its mapping entry point is unavailable.
    IcuUnavailable,
    /// ICU did not map this Windows zone name to an IANA zone.
    WindowsZoneUnmapped,
    /// ICU returned an IANA name chrono-tz does not know.
    IanaZoneUnknown,
    /// CalendarWeek::from_monday rejected the week/zone (for example a non-Monday).
    WeekInvalid,
    /// SystemTimeToTzSpecificLocalTimeEx failed for a required UTC minute.
    WindowsOffsetLookup,
    /// The Windows offset and the IANA offset differ on this week.
    OffsetMismatch,
    /// The Windows and IANA offset transition times differ on this week.
    TransitionMismatch,
    /// The offset derived from the frame's own UTC sample disagrees with the verified week.
    FrameOffsetMismatch,
}

/// An explained refusal to expose a calendar projection.  It deliberately
/// contains no offset, time zone or week that a caller could substitute for
/// the verified one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneUnavailable {
    kind: ZoneUnavailableKind,
    reason: String,
}

impl ZoneUnavailable {
    pub(crate) fn new(kind: ZoneUnavailableKind, reason: impl Into<String>) -> Self {
        Self { kind, reason: reason.into() }
    }

    /// Stable machine-readable classification for tests and UI.
    pub fn kind(&self) -> ZoneUnavailableKind { self.kind }

    /// Human-readable explanation (Russian, safe for display).
    pub fn reason(&self) -> &str { &self.reason }

    /// The verified week could not produce an IANA offset for the frame's UTC minute.
    pub fn frame_offset_unconfirmed(utc_minute: i64, actual: i32) -> Self {
        Self::new(
            ZoneUnavailableKind::FrameOffsetMismatch,
            format!(
                "не удалось подтвердить смещение кадра {actual:+} мин на UTC-минуте {utc_minute}; календарная проекция скрыта"
            ),
        )
    }

    /// The frame's UTC-derived offset does not match the verified calendar week.
    pub fn frame_offset_mismatch(utc_minute: i64, expected: i32, actual: i32) -> Self {
        Self::new(
            ZoneUnavailableKind::FrameOffsetMismatch,
            format!(
                "смещение кадра {actual:+} мин не совпало с проверенной зоной {expected:+} мин на UTC-минуте {utc_minute}; календарная проекция скрыта"
            ),
        )
    }
}

impl fmt::Display for ZoneUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.reason) }
}

impl std::error::Error for ZoneUnavailable {}

/// The Windows time zone facts read cheaply from GetDynamicTimeZoneInformation
/// for one frame.  The rule signature invalidates the cache when Windows
/// changes the transition rules without renaming the zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsZoneKey {
    name: String,
    daylight_saving_disabled: bool,
    rule_signature: u64,
}

impl WindowsZoneKey {
    /// A key for a named Windows zone.  Reads from Windows add the rule signature.
    pub fn new(name: impl Into<String>, daylight_saving_disabled: bool) -> Self {
        Self { name: name.into(), daylight_saving_disabled, rule_signature: 0 }
    }

    /// The Windows TimeZoneKeyName.
    pub fn name(&self) -> &str { &self.name }

    /// True when Windows had DST turned off for this zone.
    pub fn daylight_saving_disabled(&self) -> bool { self.daylight_saving_disabled }
}

/// The seam over Windows used by the cache: a cheap zone identity read and the
/// UTC->offset lookup that SystemTimeToTzSpecificLocalTimeEx performs.
pub trait WindowsTimeZoneProbe {
    /// Read the current dynamic zone identity and its DST-disabled flag.
    fn key(&self) -> Result<WindowsZoneKey, ZoneUnavailable>;
    /// Windows offset east of UTC for the minute beginning at `utc_minute`.
    fn offset_minutes_at(&self, utc_minute: i64) -> Option<i32>;
}

/// The real Windows implementation.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemWindowsZone;

impl WindowsTimeZoneProbe for SystemWindowsZone {
    fn key(&self) -> Result<WindowsZoneKey, ZoneUnavailable> { read_windows_zone_key() }

    fn offset_minutes_at(&self, utc_minute: i64) -> Option<i32> {
        windows_offset_minutes_at(utc_minute)
    }
}

fn systemtime_fields(time: &SYSTEMTIME) -> [u16; 8] {
    [
        time.wYear,
        time.wMonth,
        time.wDayOfWeek,
        time.wDay,
        time.wHour,
        time.wMinute,
        time.wSecond,
        time.wMilliseconds,
    ]
}

fn hash_u64(state: &mut u64, value: u64) {
    for byte in value.to_le_bytes() {
        *state ^= u64::from(byte);
        *state = state.wrapping_mul(FNV_PRIME);
    }
}

fn dynamic_zone_signature(info: &DYNAMIC_TIME_ZONE_INFORMATION) -> u64 {
    let mut hash = FNV_OFFSET;
    hash_u64(&mut hash, info.Bias as u32 as u64);
    hash_u64(&mut hash, info.StandardBias as u32 as u64);
    hash_u64(&mut hash, info.DaylightBias as u32 as u64);
    for value in systemtime_fields(&info.StandardDate) {
        hash_u64(&mut hash, u64::from(value));
    }
    for value in systemtime_fields(&info.DaylightDate) {
        hash_u64(&mut hash, u64::from(value));
    }
    hash
}

fn decode_utf16_field(field: &[u16]) -> Result<String, ZoneUnavailable> {
    let length = field.iter().position(|&unit| unit == 0).unwrap_or(field.len());
    String::from_utf16(&field[..length]).map_err(|_| {
        ZoneUnavailable::new(
            ZoneUnavailableKind::WindowsZoneNameEmpty,
            "Windows вернул имя часового пояса, которое не является строкой UTF-16",
        )
    })
}

/// Read the dynamic Windows zone key (TimeZoneKeyName + DST-disabled flag).
/// This is the cheap per-frame call; no ICU or chrono work happens here.
pub fn read_windows_zone_key() -> Result<WindowsZoneKey, ZoneUnavailable> {
    let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
    let state = unsafe { GetDynamicTimeZoneInformation(&mut info) };
    if state == TIME_ZONE_ID_INVALID {
        return Err(ZoneUnavailable::new(
            ZoneUnavailableKind::WindowsZoneRead,
            format!("не удалось прочитать динамический часовой пояс Windows (GetLastError={})", unsafe { GetLastError() }),
        ));
    }
    let name = decode_utf16_field(&info.TimeZoneKeyName)?;
    if name.is_empty() {
        return Err(ZoneUnavailable::new(
            ZoneUnavailableKind::WindowsZoneNameEmpty,
            "Windows не сообщил имя часового пояса (TimeZoneKeyName пуст)",
        ));
    }
    Ok(WindowsZoneKey {
        name,
        daylight_saving_disabled: info.DynamicDaylightTimeDisabled != 0,
        rule_signature: dynamic_zone_signature(&info),
    })
}

/// `ucal_getTimeZoneIDForWindowsID` is a UTF-16 C API.  The region argument is
/// NULL: the world (CLDR default) mapping, never a guessed region.
type GetTimeZoneIdForWindowsId = unsafe extern "C" fn(
    winid: *const u16,
    len: i32,
    region: *const std::os::raw::c_char,
    id: *mut u16,
    id_capacity: i32,
    status: *mut i32,
) -> i32;

struct IcuZoneMap {
    function: GetTimeZoneIdForWindowsId,
}

fn icu_zone_map() -> Result<&'static IcuZoneMap, ZoneUnavailable> {
    static ICU: OnceLock<Result<IcuZoneMap, ZoneUnavailable>> = OnceLock::new();
    ICU.get_or_init(load_icu_zone_map).as_ref().map_err(Clone::clone)
}

fn load_icu_zone_map() -> Result<IcuZoneMap, ZoneUnavailable> {
    let path = system32_icu_path()?;
    let module = unsafe {
        LoadLibraryExW(path.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
    };
    if module.is_null() {
        return Err(ZoneUnavailable::new(
            ZoneUnavailableKind::IcuUnavailable,
            format!("не удалось загрузить системный ICU из System32 (GetLastError={})", unsafe { GetLastError() }),
        ));
    }
    let address = unsafe { GetProcAddress(module, b"ucal_getTimeZoneIDForWindowsID\0".as_ptr()) };
    let Some(address) = address else {
        return Err(ZoneUnavailable::new(
            ZoneUnavailableKind::IcuUnavailable,
            "в системном ICU из System32 нет ucal_getTimeZoneIDForWindowsID",
        ));
    };
    // The module is kept for the process lifetime in the OnceLock.
    let function: GetTimeZoneIdForWindowsId = unsafe { std::mem::transmute(address) };
    Ok(IcuZoneMap { function })
}

fn system32_icu_path() -> Result<Vec<u16>, ZoneUnavailable> {
    let mut buffer = vec![0u16; 260];
    let mut length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
    if length == 0 {
        return Err(ZoneUnavailable::new(
            ZoneUnavailableKind::IcuUnavailable,
            format!("не удалось получить путь System32 (GetLastError={})", unsafe { GetLastError() }),
        ));
    }
    if length as usize >= buffer.len() {
        buffer.resize(length as usize + 1, 0);
        length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
        if length == 0 || length as usize >= buffer.len() {
            return Err(ZoneUnavailable::new(
                ZoneUnavailableKind::IcuUnavailable,
                "не удалось получить путь System32 для системного ICU",
            ));
        }
    }
    let mut path: Vec<u16> = buffer[..length as usize].to_vec();
    path.extend("\\icu.dll".encode_utf16());
    path.push(0);
    Ok(path)
}

/// Map a Windows time zone name to an IANA identifier with the system ICU.
///
/// Only `%SystemRoot%\\System32\\icu.dll` is loaded (by absolute path, with
/// LOAD_LIBRARY_SEARCH_SYSTEM32), and only via LoadLibraryExW.  A missing
/// library, missing export or unknown name is an explained error, never a
/// stale or guessed zone.  The region argument is NULL (world mapping).
pub fn windows_id_to_iana(windows_id: &str) -> Result<String, ZoneUnavailable> {
    if windows_id.is_empty() {
        return Err(ZoneUnavailable::new(
            ZoneUnavailableKind::WindowsZoneNameEmpty,
            "Windows не сообщил имя часового пояса",
        ));
    }
    let map = icu_zone_map()?;
    let wide: Vec<u16> = windows_id.encode_utf16().collect();
    let Ok(len) = i32::try_from(wide.len()) else {
        return Err(ZoneUnavailable::new(
            ZoneUnavailableKind::WindowsZoneUnmapped,
            "имя часового пояса Windows слишком длинное для ICU",
        ));
    };
    let mut output = [0u16; 128];
    let mut status: i32 = 0;
    let written = unsafe {
        (map.function)(
            wide.as_ptr(),
            len,
            std::ptr::null(),
            output.as_mut_ptr(),
            output.len() as i32,
            &mut status,
        )
    };
    if status > 0 {
        return Err(ZoneUnavailable::new(
            ZoneUnavailableKind::IcuUnavailable,
            format!("ICU не смог сопоставить пояс Windows «{windows_id}» (код ошибки {status})"),
        ));
    }
    if written <= 0 {
        return Err(ZoneUnavailable::new(
            ZoneUnavailableKind::WindowsZoneUnmapped,
            format!("ICU не сопоставил часовой пояс Windows «{windows_id}» с зоной IANA"),
        ));
    }
    let written = written as usize;
    if written >= output.len() {
        return Err(ZoneUnavailable::new(
            ZoneUnavailableKind::IcuUnavailable,
            format!("ICU вернул слишком длинный идентификатор для пояса Windows «{windows_id}»"),
        ));
    }
    String::from_utf16(&output[..written]).map_err(|_| {
        ZoneUnavailable::new(
            ZoneUnavailableKind::IanaZoneUnknown,
            format!("ICU вернул нестроковый идентификатор зоны для пояса Windows «{windows_id}»"),
        )
    })
}

fn windows_offset_minutes_at(utc_minute: i64) -> Option<i32> {
    let utc_day = i32::try_from(utc_minute.div_euclid(1440)).ok()?;
    let date = ScheduleDate::from_ordinal(utc_day)?;
    let minute_of_day = utc_minute.rem_euclid(1440);
    let utc = SYSTEMTIME {
        wYear: date.year(),
        wMonth: u16::from(date.month()),
        wDayOfWeek: 0,
        wDay: u16::from(date.day()),
        wHour: (minute_of_day / 60) as u16,
        wMinute: (minute_of_day % 60) as u16,
        wSecond: 0,
        wMilliseconds: 0,
    };
    let mut local = SYSTEMTIME::default();
    // A null pointer means the currently active dynamic Windows time zone;
    // this honours the user's "DST disabled" setting.
    let ok = unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) };
    if ok == 0 {
        return None;
    }
    if local.wMonth == 0 || local.wMonth > 12 || local.wDay == 0 || local.wHour >= 24 || local.wMinute >= 60 {
        return None;
    }
    let local_date = ScheduleDate::new(local.wYear, local.wMonth as u8, local.wDay as u8)?;
    let local_minutes = i64::from(local_date.ordinal()) * 1440
        + i64::from(local.wHour) * 60
        + i64::from(local.wMinute);
    i32::try_from(local_minutes - utc_minute).ok()
}

fn chrono_offset_minutes(timezone: Tz, utc_minute: i64) -> Option<i32> {
    let seconds = utc_minute.checked_mul(60)?;
    let instant = Utc.timestamp_opt(seconds, 0).single()?;
    let offset = timezone.offset_from_utc_datetime(&instant.naive_utc()).fix();
    let seconds = offset.local_minus_utc();
    if seconds % 60 != 0 {
        return None;
    }
    i32::try_from(seconds / 60).ok()
}

fn offset_mismatch(utc_minute: i64, expected: i32, actual: i32) -> ZoneUnavailable {
    ZoneUnavailable::new(
        ZoneUnavailableKind::OffsetMismatch,
        format!(
            "смещение Windows {actual:+} мин не совпало с IANA {expected:+} мин на UTC-минуте {utc_minute}; календарная проекция скрыта"
        ),
    )
}

fn windows_lookup_failed(utc_minute: i64) -> ZoneUnavailable {
    ZoneUnavailable::new(
        ZoneUnavailableKind::WindowsOffsetLookup,
        format!("Windows не вернул местное время для UTC-минуты {utc_minute}; календарная проекция скрыта"),
    )
}

fn first_offset_change<P: WindowsTimeZoneProbe + ?Sized>(
    windows: &P,
    from: i64,
    to: i64,
    before: i32,
) -> Result<i64, ZoneUnavailable> {
    let mut low = from;
    let mut high = to;
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        let offset = windows
            .offset_minutes_at(middle)
            .ok_or_else(|| windows_lookup_failed(middle))?;
        if offset == before {
            low = middle;
        } else {
            high = middle;
        }
    }
    Ok(high)
}

/// Verify the chrono-tz week against the Windows rules on the same UTC minutes:
/// the offset at the start and end, a regular grid of offsets and every
/// transition time (found by binary search between grid samples).  When
/// Windows has DST disabled, SystemTimeToTzSpecificLocalTimeEx returns the
/// constant standard offset and this comparison rejects a chrono week that
/// would still apply a DST transition.
fn verify_week<P: WindowsTimeZoneProbe + ?Sized>(
    week: &CalendarWeek,
    timezone: Tz,
    windows: &P,
) -> Result<(), ZoneUnavailable> {
    let start_seconds = week.start_utc().timestamp();
    let end_seconds = week.end_utc().timestamp();
    if start_seconds % 60 != 0 || end_seconds % 60 != 0 {
        return Err(ZoneUnavailable::new(
            ZoneUnavailableKind::WeekInvalid,
            "границы недели не приходятся на целые UTC-минуты",
        ));
    }
    let start = start_seconds / 60;
    let end = end_seconds / 60;
    if end <= start {
        return Err(ZoneUnavailable::new(
            ZoneUnavailableKind::WeekInvalid,
            "пустая или обратная граница недели",
        ));
    }

    let expected_start = chrono_offset_minutes(timezone, start).ok_or_else(|| {
        ZoneUnavailable::new(ZoneUnavailableKind::WeekInvalid, "не удалось вычислить смещение IANA")
    })?;
    let actual_start = windows
        .offset_minutes_at(start)
        .ok_or_else(|| windows_lookup_failed(start))?;
    if expected_start != actual_start {
        return Err(offset_mismatch(start, expected_start, actual_start));
    }

    let mut chrono_transitions = Vec::new();
    let mut previous = expected_start;
    for minute in (start + 1)..=end {
        let current = chrono_offset_minutes(timezone, minute).ok_or_else(|| {
            ZoneUnavailable::new(ZoneUnavailableKind::WeekInvalid, "не удалось вычислить смещение IANA")
        })?;
        if current != previous {
            chrono_transitions.push(minute);
            previous = current;
        }
    }

    let mut windows_transitions = Vec::new();
    let mut previous_point = start;
    let mut previous_offset = actual_start;
    let mut next_point = start + VERIFY_STEP_MINUTES;
    loop {
        let point = next_point.min(end);
        let actual = windows
            .offset_minutes_at(point)
            .ok_or_else(|| windows_lookup_failed(point))?;
        let expected = chrono_offset_minutes(timezone, point).ok_or_else(|| {
            ZoneUnavailable::new(ZoneUnavailableKind::WeekInvalid, "не удалось вычислить смещение IANA")
        })?;
        if actual != expected {
            return Err(offset_mismatch(point, expected, actual));
        }
        if actual != previous_offset {
            windows_transitions.push(first_offset_change(windows, previous_point, point, previous_offset)?);
        }
        if point == end {
            break;
        }
        previous_point = point;
        previous_offset = actual;
        next_point = point + VERIFY_STEP_MINUTES;
    }

    if windows_transitions != chrono_transitions {
        return Err(ZoneUnavailable::new(
            ZoneUnavailableKind::TransitionMismatch,
            format!(
                "переходы смещения Windows на неделе не совпали с IANA (Windows: {} перех., IANA: {} перех.); календарная проекция скрыта",
                windows_transitions.len(),
                chrono_transitions.len()
            ),
        ));
    }
    Ok(())
}

/// Opaque deterministic fingerprint of the verified zone binding.  It covers
/// the Windows identifier (so a rename with an equal offset is a new version),
/// the IANA identifier, the DST-disabled flag and the real UTC week boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CalendarZoneVersion(u64);

impl CalendarZoneVersion {
    /// Raw fingerprint value for diagnostics and cross-session comparisons.
    pub fn get(self) -> u64 { self.0 }
}

/// A verified calendar week.  It exists only when the ICU mapping, the
/// chrono-tz week and the Windows offset/transition check all agreed for the
/// observed Windows zone and the local Monday.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarZone {
    windows_id: String,
    iana_id: String,
    daylight_saving_disabled: bool,
    week: CalendarWeek,
    version: CalendarZoneVersion,
}

impl CalendarZone {
    fn new(key: &WindowsZoneKey, iana_id: String, week: CalendarWeek) -> Self {
        let version = CalendarZoneVersion(calendar_zone_version(
            &key.name,
            &iana_id,
            key.daylight_saving_disabled,
            &week,
        ));
        Self {
            windows_id: key.name.clone(),
            iana_id,
            daylight_saving_disabled: key.daylight_saving_disabled,
            week,
            version,
        }
    }

    /// The Windows TimeZoneKeyName this week was verified for.
    pub fn windows_id(&self) -> &str { &self.windows_id }

    /// The IANA identifier returned by the system ICU.
    pub fn iana_id(&self) -> &str { &self.iana_id }

    /// The IANA zone used to build the week.
    pub fn timezone(&self) -> Tz { self.week.timezone() }

    /// The verified Monday week with its real UTC boundaries.
    pub fn calendar_week(&self) -> &CalendarWeek { &self.week }

    /// True when Windows had DST disabled when this week was verified.
    pub fn daylight_saving_disabled(&self) -> bool { self.daylight_saving_disabled }

    /// Version of this exact binding; a different Windows id is a new version.
    pub fn version(&self) -> CalendarZoneVersion { self.version }

    /// The IANA offset for this zone at the given UTC minute.
    pub fn offset_minutes_at(&self, utc_minute: i64) -> Option<i32> {
        chrono_offset_minutes(self.week.timezone(), utc_minute)
    }
}

fn calendar_zone_version(
    windows_id: &str,
    iana_id: &str,
    daylight_saving_disabled: bool,
    week: &CalendarWeek,
) -> u64 {
    let mut hash = FNV_OFFSET;
    for byte in windows_id.as_bytes().iter().chain(std::iter::once(&0xff)) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    for byte in iana_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash_u64(&mut hash, u64::from(daylight_saving_disabled));
    hash_u64(&mut hash, week.start_utc().timestamp() as u64);
    hash_u64(&mut hash, week.end_utc().timestamp() as u64);
    hash
}

/// Ready = the only value the calendar projection may use.  Unavailable hides
/// just the calendar projection and carries its reason; it never offers a
/// fallback offset.
pub type CalendarZoneState = Result<CalendarZone, ZoneUnavailable>;

fn resolve_calendar_zone<P: WindowsTimeZoneProbe + ?Sized>(
    key: &WindowsZoneKey,
    monday: ScheduleDate,
    windows: &P,
) -> CalendarZoneState {
    let iana = windows_id_to_iana(&key.name)?;
    let timezone: Tz = iana.parse().map_err(|_| {
        ZoneUnavailable::new(
            ZoneUnavailableKind::IanaZoneUnknown,
            format!("ICU вернул неизвестную зону IANA «{iana}» для пояса Windows «{}»", key.name),
        )
    })?;
    let naive = NaiveDate::from_ymd_opt(
        i32::from(monday.year()),
        u32::from(monday.month()),
        u32::from(monday.day()),
    )
    .ok_or_else(|| {
        ZoneUnavailable::new(ZoneUnavailableKind::WeekInvalid, "дата понедельника вне календаря")
    })?;
    let week = CalendarWeek::from_monday(naive, timezone).map_err(|_| {
        ZoneUnavailable::new(
            ZoneUnavailableKind::WeekInvalid,
            format!("не удалось построить неделю {monday} в зоне {iana}"),
        )
    })?;
    verify_week(&week, timezone, windows)?;
    Ok(CalendarZone::new(key, iana, week))
}

#[derive(Default)]
struct CacheInner {
    key: Option<WindowsZoneKey>,
    monday: Option<ScheduleDate>,
    state: Option<CalendarZoneState>,
}

/// Per-window cache of the verified calendar zone.  `update` reads the cheap
/// Windows key every time but runs the ICU mapping and the week verification
/// only when the key (identifier, DST flag, rule signature) or the local
/// Monday changed.  Interior mutability keeps the existing `&ShellState` view
/// preparation path intact.
#[derive(Default)]
pub struct CalendarZoneCache {
    inner: RefCell<CacheInner>,
}

impl CalendarZoneCache {
    /// A cache with no remembered zone: the first update always verifies.
    pub fn new() -> Self { Self::default() }

    /// Drop the memory of the last verification; the next update verifies
    /// again even if the Windows key and the Monday are unchanged.
    pub fn invalidate(&self) {
        *self.inner.borrow_mut() = CacheInner::default();
    }

    /// The last state, if any update happened since the last invalidate.
    pub fn state(&self) -> Option<CalendarZoneState> {
        self.inner.borrow().state.clone()
    }

    /// Observe the Windows zone and local Monday.  On a cache hit no ICU call
    /// or weekly offset comparison happens.  A failure replaces any previous
    /// ready state, so a stale calendar week is never returned.
    pub fn update<P: WindowsTimeZoneProbe + ?Sized>(
        &self,
        windows: &P,
        local_monday: ScheduleDate,
    ) -> CalendarZoneState {
        let mut inner = self.inner.borrow_mut();
        match windows.key() {
            Ok(key) => {
                let same = inner.key.as_ref() == Some(&key) && inner.monday == Some(local_monday);
                if !same {
                    let state = resolve_calendar_zone(&key, local_monday, windows);
                    inner.key = Some(key);
                    inner.monday = Some(local_monday);
                    inner.state = Some(state);
                }
            }
            Err(error) => {
                inner.key = None;
                inner.monday = None;
                inner.state = Some(Err(error));
            }
        }
        inner.state.clone().expect("calendar zone state was set above")
    }
}
