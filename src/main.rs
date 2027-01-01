#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! M-WINDOW — the Windows shell and the only module that touches the OS,
//! the clock, the filesystem or font bytes.

// START_MODULE_CONTRACT
//   PURPOSE: Run the native W-Clock window: parse arguments, read fresh local time, hold the current snapshot and repaint through M-PAPER.
//   SCOPE: CLI, TimeSource adapters, Windows layered window, DPI, GDI DIB handoff, taskbar/Alt+Tab iconic thumbnails, own clock icon, taskbar hover preview, minimize/restore, power/time notifications, popup menu and mouse input; schedule ring storage load/save, the "Расписания" dialog integration, live preview and rollback, countdown caption, calendar warnings and ring-aware geometry; the ordinary window's async CalendarWindow bridge, calendar projection into the shared stack, one PublishedView (frame, layout, index, version, frame UTC minute and local dial second), calendar-safe fallback; native TOOLTIPS_CLASSW calendar-band tooltip (separate from the taskbar hover preview) with wheel scrolling, same-frame refresh/hide and 401/403/week-change closure; debug builds also accept the --at/--size launch overrides without touching the system clock.
//   DEPENDS: M-WEEK, M-PAPER, M-SCHEDULE, M-CALENDAR-SYNC
//   LINKS: M-WINDOW, V-M-WINDOW, M-WEEK, M-PAPER, M-SCHEDULE, V-M-SCHEDULE, M-CALENDAR-SYNC
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   Options - parsed command line; demo is enabled only by --demo.
//   ArgsError - rejected command-line input.
//   parse_args - parse application arguments without argv[0].
//   TimeSource, TimeSample - injectable coherent reader: local fields, UTC minute and offset from one sample.
//   SystemTimeSource - one GetSystemTime read converted to local by the current Windows zone.
//   TestTimeSource - deterministic test source (replacement for the OS clock).
//   FixedTimeSource - debug-build-only source fixed at --at; never used without it.
//   calendar_zone_for_frame - verified calendar week or explained hidden state for this frame.
//   PublishedView - the single atomic publication: frame pixels, Paper layout, calendar projection/index and view version.
//   calendar_safe_fallback, hide_for_calendar_recovery - a calendar-free frame (or hide) after a failed refresh with stale calendar data.
//   surface_has_calendar, calendar_surface_at_risk - what the real layered surface last presented, independent of an iconic adoption that skipped present_layered.
//   refresh_must_present, recovery_show_after_present - hidden+minimized recovery presents the fresh frame first and only returns the window to the taskbar minimized (never restores it).
//   calendar_surface_failure - wheel/DPI/preview present failure runs the calendar-safe fallback when the real surface is at risk.
//   on_calendar_view_message - coalesced WM_CALENDAR_VIEW_CHANGED handler; re-arms the gate after applying the frame version.
//   refresh_calendar_tooltip - recompute one native calendar-band tooltip from the displayed layout + projection of one PublishedView; no-op on a stable anchor, force after frame replacement.
//   hide_calendar_tooltip / destroy_calendar_tooltip - deactivate the tracked tooltip, stop its leave timer, or destroy the TOOLTIPS_CLASSW window on close.
//   calendar_tooltip_wheel - scroll the paged match list without entering the clock zoom path; the wheel outside the list keeps its normal zoom.
//   start_calendar_bridge - ordinary window starts the async CalendarWindow bridge; --demo returns None without initializing it.
//   refresh_clock - one TimeSource sample -> local fields, snapshot, UTC minute, offset and next-minute delay.
//   delay_to_next_minute - milliseconds from fresh fields to the next minute edge.
//   clamp_diameter_logical_px - keep the logical diameter at or above the Paper minimum.
//   zoom_diameter_logical_px - one wheel step in logical diameter, clamped to [min, max].
//   premultiplied_rgba_to_bgra - in-place shell-side RGBA -> BGRA swap for the layered DIB buffer.
//   DEFAULT_DIAMETER_LOGICAL_PX - initial on-screen diameter in logical pixels.
//   thumbnail_max_size - split WM_DWMSENDICONICTHUMBNAIL bounds (HIWORD width, LOWORD height).
//   thumbnail_pixels - clean downscale of the complete own frame for iconic thumbnails (no overlay).
//   make_clock_icon - draw the distinctive clock HICON for taskbar and Alt+Tab.
//   on_dwm_thumbnail, on_dwm_live_preview - answer DWM iconic preview requests from own BGRA frames.
//   run_window - register the class, own the message loop and return its exit code.
//   main - process entry point.
//   preview_rings - show a dialog-owned draft ring list live without saving it.
//   commit_rings - validate, save and adopt a draft ring list.
//   calendar_warnings - per-list-index calendar coverage warnings for the dialog.
//   build_ring_overlay - visible ring layers and the countdown caption from a list at a real UTC minute.
//   centered_destination - top-left for a new frame that keeps the current window centre.
//   open_schedules_dialog - run the modal schedule dialog and always roll the preview back on exit.
//   countdown_state_line - "До конца/До начала: N ч MM мин" center caption.
// END_MODULE_MAP

use std::cell::RefCell;
use std::ffi::c_void;
use std::fmt;
use std::mem::size_of;
use std::sync::Arc;
use std::time::Duration;

use w_clock::paper;
use w_clock::schedule::{
    self, Date as ScheduleDate, LocalOffset, Ring, ScheduleList, ScheduleRules, SystemLocalOffset,
};
use w_clock::storage::Storage;
use w_clock::week::{LocalDateTime, WeekError, WeekSnapshot};

use crate::calendar_sync::appearance::{
    next_appearance_request, AppearanceUpdate, CalendarAppearance, CalendarAppearanceDraft,
};
use crate::calendar_sync::coordinator::CalendarView;
use crate::calendar_sync::projection::{CalendarLayerId, CalendarProjection};
use crate::calendar_sync::tooltip::{
    self, CalendarTooltip, TooltipNow,
};
use crate::calendar_sync::window::{CalendarWindow, WM_CALENDAR_VIEW_CHANGED};
use crate::calendar_sync::zone::{
    CalendarZoneCache, CalendarZoneState, SystemWindowsZone, WindowsTimeZoneProbe, ZoneUnavailable,
};

use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE,
    SYSTEMTIME, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint,
    GetDC, GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER,
    BLENDFUNCTION, AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    ClientToScreen, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, ScreenToClient,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
    VK_LBUTTON, VK_RBUTTON,
};
use windows_sys::Win32::System::SystemInformation::GetSystemTime;
use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTimeEx;
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, TOOLTIPS_CLASSW, TTF_ABSOLUTE,
    TTF_TRACK, TTM_ADDTOOLW, TTM_SETMAXTIPWIDTH, TTM_TRACKACTIVATE, TTM_TRACKPOSITION,
    TTM_UPDATETIPTEXTW, TTTOOLINFOW, TTS_ALWAYSTIP, TTS_NOANIMATE, TTS_NOPREFIX, WM_MOUSELEAVE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallWindowProcW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, GetSystemMetrics, GetWindowRect, KillTimer, LoadCursorW, PostMessageW,
    PostQuitMessage, RegisterClassExW, SendMessageW,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, TrackPopupMenu, TranslateMessage,
    UpdateLayeredWindow, GetAncestor, GetClassNameW, WindowFromPoint, CS_HREDRAW, CS_VREDRAW,
    GA_ROOT, GWLP_WNDPROC, GW_OWNER, HTCAPTION, HTTRANSPARENT, HICON, ICON_BIG, ICON_SMALL,
    ICONINFO, IDC_ARROW, IsWindow, IsWindowVisible,
    MA_NOACTIVATE, MF_CHECKED, MF_POPUP, MF_STRING, MSG,
    PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    ULW_ALPHA,
    WHEEL_DELTA, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN,
    WM_MOUSEACTIVATE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_NULL, WM_PAINT,
    WM_POWERBROADCAST, WM_RBUTTONUP,
    WM_SETICON, WM_SETTINGCHANGE, WM_SIZE, WM_TIMECHANGE, WM_TIMER, WNDCLASSEXW,
    WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, SIZE_MINIMIZED, SW_HIDE, IsIconic,
    GetWindow, GetWindowLongPtrW, SetWindowLongPtrW,
    WM_KEYDOWN, WM_KILLFOCUS, WM_MOUSEMOVE, WM_SHOWWINDOW, WNDPROC,
};

mod rings_dialog;
// Private module of the binary (T-002 storage boundary); not opened from main yet.
mod calendar_sync;
mod calendar_dialog;
// T-002 Google Desktop login: OAuth/PKCE and loopback callback; not wired to UI yet.
mod google;

// Minimal DWM imports used only for taskbar/Alt+Tab iconic previews. They are
// declared here so Cargo.toml and Cargo.lock need no extra windows-sys feature.
#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(hwnd: HWND, attribute: u32, value: *const c_void, size: u32) -> i32;
    fn DwmSetIconicThumbnail(hwnd: HWND, bitmap: HBITMAP, flags: u32) -> i32;
    fn DwmSetIconicLivePreviewBitmap(
        hwnd: HWND,
        bitmap: HBITMAP,
        client_offset: *const POINT,
        flags: u32,
    ) -> i32;
    fn DwmInvalidateIconicBitmaps(hwnd: HWND) -> i32;
}

/// Minimal MSAA/COM imports for identifying the hovered taskbar button by name.
#[repr(C)]
#[derive(Clone, Copy)]
struct Variant {
    vt: u16,
    reserved: [u16; 3],
    data: [u64; 2],
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *const c_void, coinit: u32) -> i32;
    fn CoUninitialize();
}

#[link(name = "oleacc")]
unsafe extern "system" {
    fn AccessibleObjectFromPoint(
        point: POINT,
        accessible: *mut *mut c_void,
        child: *mut Variant,
    ) -> i32;
}

#[link(name = "oleaut32")]
unsafe extern "system" {
    fn SysStringLen(bstr: *mut u16) -> u32;
    fn SysFreeString(bstr: *mut u16);
}

const DWMWA_FORCE_ICONIC_REPRESENTATION: u32 = 7;
const DWMWA_HAS_ICONIC_BITMAP: u32 = 10;
const WM_DWMSENDICONICTHUMBNAIL: u32 = 0x0323;
const WM_DWMSENDICONICLIVEPREVIEWBITMAP: u32 = 0x0326;

/// A borderless popup that still takes part in the taskbar and Alt+Tab.
const SHELL_WINDOW_STYLE: u32 = WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU;
const SHELL_WINDOW_EX_STYLE: u32 = WS_EX_LAYERED | WS_EX_APPWINDOW;

/// Separate, click-through taskbar hover preview: no taskbar button of its own.
const HOVER_WINDOW_EX_STYLE: u32 =
    WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOPMOST;

/// Initial window diameter in logical (96-DPI) pixels; always >= the Paper minimum.
pub const DEFAULT_DIAMETER_LOGICAL_PX: f32 = 600.0;

/// Largest logical diameter the wheel can reach, so a long scroll cannot allocate an enormous DIB.
const MAX_DIAMETER_LOGICAL_PX: f32 = 1600.0;
/// One wheel notch grows or shrinks the logical diameter by this factor.
const WHEEL_ZOOM_FACTOR: f32 = 1.1;

const TIMER_MINUTE: usize = 1;
const TIMER_WATCHDOG: usize = 2;
const TIMER_HOVER: usize = 3;
/// T-010 tooltip lifetime: only to notice that the pointer left a tooltip it
/// is currently over (the main window receives no mouse move in that case).
const TIMER_CALENDAR_TOOLTIP: usize = 4;
const CALENDAR_TOOLTIP_POLL_MS: u32 = 120;
/// Private window message from the native tooltip's wheel subclass (the
/// tooltip may receive the wheel itself when the pointer is over its list).
/// WPARAM is the signed wheel delta, LPARAM is 0 and no pointer is sent.
const WM_CALENDAR_TOOLTIP_WHEEL: u32 = 0x8000 + 0x108;
/// The single tool id inside our TOOLTIPS_CLASSW window.
const CALENDAR_TOOLTIP_TOOL_ID: usize = 1;
/// ComCtl32's `TTTOOLINFOW_V2_SIZE`: the TOOLINFO layout WITHOUT the optional
/// trailing `lpReserved` pointer. `size_of::<TTTOOLINFOW>()` in windows-sys
/// includes that pointer (72 bytes on x64); `TTM_ADDTOOLW` rejects the full
/// size with 0, so every message that carries TOOLINFO must use this V2 size
/// (64 on x64, and the same pointer-width convention on other bitness).
const TTTOOLINFOW_V2_SIZE: usize = size_of::<TTTOOLINFOW>() - size_of::<*mut c_void>();
/// Zone-change watchdog period. It must be at most one second.
const WATCHDOG_INTERVAL_MS: u32 = 500;
/// Light cursor polling (GetCursorPos only) for the taskbar hover preview.
const HOVER_POLL_MS: u32 = 120;
/// Consecutive unchanged polls before the accessible-name check (about 360 ms).
const HOVER_DWELL_TICKS: u32 = 3;
const HOVER_LOGICAL_SIDE: f32 = 400.0;
const MENU_EXIT: usize = 101;
const MENU_SCHEDULES: usize = 102;
const MENU_WEEK_ARC: usize = 103;
const MENU_CALENDAR_CONNECT: usize = 104;
const MENU_GOOGLE_CONNECT: usize = 105;

/// What a «Календари» submenu command does. Kept pure so a test can pin the
/// two ids to their providers: the Yandex item only opens the Yandex page,
/// while the Google item also starts the explicit browser sign-in. Both go to
/// the SAME calendar manager — never to the schedules file dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CalendarMenuRoute {
    YandexPage,
    GooglePageAndLogin,
}

fn calendar_menu_route(command: usize) -> Option<CalendarMenuRoute> {
    match command {
        MENU_CALENDAR_CONNECT => Some(CalendarMenuRoute::YandexPage),
        MENU_GOOGLE_CONNECT => Some(CalendarMenuRoute::GooglePageAndLogin),
        _ => None,
    }
}

#[cfg(debug_assertions)]
const USAGE: &str = "usage: w-clock [--demo] [--at YYYY-MM-DDTHH:MM[:SS[.mmm]]] [--size LOGICAL_PX]\n  --at and --size exist only in debug builds: --at substitutes one fixed local moment, --size sets\n  the logical diameter (never below 400).";
#[cfg(not(debug_assertions))]
const USAGE: &str = "usage: w-clock [--demo]";

/// Command-line options. `demo` is the only switch that enables the demo mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Options {
    pub demo: bool,
}

/// Invalid command-line arguments. The string is user-facing and names the field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgsError(pub String);

impl fmt::Display for ArgsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ArgsError {}

// START_CONTRACT: parse_args
//   PURPOSE: Parse arguments without argv[0] into Options; --demo is the only demo switch.
//   INPUTS: { args: IntoIterator<Item = impl AsRef<str>> - command-line arguments without the program name }
//   OUTPUTS: { Result<Options, ArgsError> - demo=false unless --demo was present; unknown arguments are errors }
//   SIDE_EFFECTS: none
// END_CONTRACT: parse_args
pub fn parse_args<I, S>(args: I) -> Result<Options, ArgsError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut options = Options::default();
    for arg in args {
        match arg.as_ref() {
            "--demo" => options.demo = true,
            other => return Err(ArgsError(format!("unknown argument: {other}"))),
        }
    }
    Ok(options)
}

/// Arguments of the process entry point: the public CLI plus, in debug builds
/// only, the launch overrides that substitute local time or the initial size.
#[derive(Debug, Clone, PartialEq, Default)]
struct LaunchOptions {
    options: Options,
    #[cfg(debug_assertions)]
    debug: DebugOptions,
}

/// Debug-build-only launch overrides; release builds reject --at and --size as
/// unknown arguments.
#[cfg(debug_assertions)]
#[derive(Debug, Clone, PartialEq, Default)]
struct DebugOptions {
    at: Option<LocalDateTime>,
    diameter_logical_px: Option<f32>,
}

/// Parse once: in debug builds the debug-only switches are removed first, then
/// `parse_args` is the single parser for the public flags (--demo, unknown args).
fn parse_launch_args<I, S>(args: I) -> Result<LaunchOptions, ArgsError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    #[cfg(debug_assertions)]
    {
        let (public_args, debug) = split_debug_args(args)?;
        Ok(LaunchOptions {
            options: parse_args(public_args)?,
            debug,
        })
    }
    #[cfg(not(debug_assertions))]
    {
        Ok(LaunchOptions {
            options: parse_args(args)?,
        })
    }
}

/// Pull the debug-only overrides out of the argument list. What remains goes to
/// `parse_args`, so the public parser is not duplicated.
#[cfg(debug_assertions)]
fn split_debug_args<I, S>(args: I) -> Result<(Vec<String>, DebugOptions), ArgsError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut public_args = Vec::new();
    let mut debug = DebugOptions::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_ref() {
            "--at" => {
                let value = args
                    .next()
                    .ok_or_else(|| ArgsError("--at needs YYYY-MM-DDTHH:MM[:SS[.mmm]]".to_owned()))?;
                debug.at = Some(parse_local_datetime(value.as_ref())?);
            }
            "--size" => {
                let value = args
                    .next()
                    .ok_or_else(|| ArgsError("--size needs a logical diameter".to_owned()))?;
                let diameter = parse_decimal::<f32>(value.as_ref(), "--size value")?;
                if !diameter.is_finite() || diameter <= 0.0 {
                    return Err(ArgsError(format!(
                        "invalid --size value {:?}: expected a positive finite number",
                        value.as_ref()
                    )));
                }
                debug.diameter_logical_px = Some(diameter);
            }
            _ => public_args.push(arg.as_ref().to_owned()),
        }
    }
    Ok((public_args, debug))
}

#[cfg(any(debug_assertions, test))]
fn parse_decimal<T: std::str::FromStr>(text: &str, what: &str) -> Result<T, ArgsError> {
    text.parse::<T>()
        .map_err(|_| ArgsError(format!("invalid {what} {text:?}")))
}

/// Parse the `--at` local wall-clock value. It is passed straight to the
/// local-time fields and never changes the system clock: no timezone suffix is accepted.
#[cfg(any(debug_assertions, test))]
fn parse_local_datetime(text: &str) -> Result<LocalDateTime, ArgsError> {
    let trimmed = text.trim();
    let (date_part, time_part) = trimmed
        .split_once('T')
        .or_else(|| trimmed.split_once(' '))
        .ok_or_else(|| {
            ArgsError(format!(
                "invalid --at value {text:?}: expected YYYY-MM-DDTHH:MM[:SS[.mmm]]"
            ))
        })?;

    let mut date = date_part.split('-');
    let year = parse_decimal::<i32>(date.next().unwrap_or(""), "year in --at")?;
    let month = parse_decimal::<u8>(date.next().unwrap_or(""), "month in --at")?;
    let day = parse_decimal::<u8>(date.next().unwrap_or(""), "day in --at")?;
    if date.next().is_some() {
        return Err(ArgsError(format!("invalid --at date {date_part:?}")));
    }

    let mut time = time_part.split(':');
    let hour = parse_decimal::<u8>(time.next().unwrap_or(""), "hour in --at")?;
    let minute = parse_decimal::<u8>(time.next().unwrap_or(""), "minute in --at")?;
    let (second, millisecond) = match time.next() {
        None => (0_u8, 0_u16),
        Some(seconds) => {
            let (whole, fraction) = match seconds.split_once('.') {
                Some(parts) => parts,
                None => (seconds, ""),
            };
            let second = parse_decimal::<u8>(whole, "second in --at")?;
            let millisecond = if fraction.is_empty() {
                0
            } else if fraction.len() > 3 || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(ArgsError(format!("invalid milliseconds in --at: {seconds:?}")));
            } else {
                let value = parse_decimal::<u16>(fraction, "milliseconds in --at")?;
                match fraction.len() {
                    1 => value * 100,
                    2 => value * 10,
                    _ => value,
                }
            };
            (second, millisecond)
        }
    };
    if time.next().is_some() {
        return Err(ArgsError(format!("invalid --at time {time_part:?}")));
    }
    if !(1..=12).contains(&month)
        || day == 0
        || hour > 23
        || minute > 59
        || second > 59
        || millisecond > 999
    {
        return Err(ArgsError(format!("invalid --at value {text:?}: field out of range")));
    }
    w_clock::week::weekday_from_date(year, month, day)
        .map_err(|error| ArgsError(format!("invalid --at value {text:?}: {error}")))?;
    Ok(LocalDateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
        millisecond,
    })
}

// START_CONTRACT: TimeSource::sample
//   PURPOSE: Take one coherent fresh clock sample: local wall fields, real UTC minute and UTC offset all come from the same instant.
//   INPUTS: { self: &TimeSource }
//   OUTPUTS: { TimeSample - local date/time, UTC minute and offset east of UTC }
//   SIDE_EFFECTS: SystemTimeSource reads the Windows UTC clock once and converts that same SYSTEMTIME to local with the current dynamic Windows zone
// END_CONTRACT: TimeSource::sample
/// One coherent frame reading. `local` and `offset_minutes` describe the same
/// instant as `utc_minute`; a frame never combines separate local and UTC reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeSample {
    pub local: LocalDateTime,
    pub utc_minute: i64,
    /// Offset east of UTC in minutes implied by this same reading.
    pub offset_minutes: i32,
}

pub trait TimeSource {
    /// Fresh sample for one frame; never a cached startup value.
    fn sample(&self) -> TimeSample;
}

/// Real Windows time. One GetSystemTime reading is the only clock read; the
/// local wall fields are the conversion of that same SYSTEMTIME by the current
/// dynamic Windows zone, which honours a disabled DST setting. The offset is
/// the difference between those two forms of the same instant.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemTimeSource;

impl TimeSource for SystemTimeSource {
    fn sample(&self) -> TimeSample {
        let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
        unsafe { GetSystemTime(&mut utc) };
        sample_from_utc_systemtime(&utc)
    }
}

fn local_fields(systemtime: &SYSTEMTIME) -> LocalDateTime {
    LocalDateTime {
        year: i32::from(systemtime.wYear),
        month: systemtime.wMonth as u8,
        day: systemtime.wDay as u8,
        hour: systemtime.wHour as u8,
        minute: systemtime.wMinute as u8,
        second: systemtime.wSecond as u8,
        millisecond: systemtime.wMilliseconds,
    }
}

fn local_minute_ordinal(local: &LocalDateTime) -> Option<i64> {
    let year = u16::try_from(local.year).ok()?;
    let date = ScheduleDate::new(year, local.month, local.day)?;
    if local.hour >= 24 || local.minute >= 60 {
        return None;
    }
    Some(
        i64::from(date.ordinal()) * 1440
            + i64::from(local.hour) * 60
            + i64::from(local.minute),
    )
}

fn offset_minutes_from_local(local: &LocalDateTime, utc_minute: i64) -> Option<i32> {
    i32::try_from(local_minute_ordinal(local)? - utc_minute).ok()
}

/// Convert the same UTC SYSTEMTIME that produced `utc_minute` to local wall
/// fields and their offset. If Windows refuses the conversion, shift the same
/// UTC minute by the GetTimeZoneInformation bias: never take a second clock read.
fn sample_from_utc_systemtime(utc: &SYSTEMTIME) -> TimeSample {
    let utc_minute = utc_minute_from_systemtime(utc).unwrap_or(0);
    let mut local = SYSTEMTIME::default();
    let ok = unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), utc, &mut local) };
    let local = if ok != 0 {
        local_fields(&local)
    } else {
        local_from_shifted_utc(utc_minute, fallback_system_offset_minutes(), utc)
    };
    let offset_minutes = offset_minutes_from_local(&local, utc_minute).unwrap_or(0);
    TimeSample { local, utc_minute, offset_minutes }
}

fn local_from_shifted_utc(utc_minute: i64, offset_minutes: i32, utc: &SYSTEMTIME) -> LocalDateTime {
    let shifted = w_clock::schedule::local_datetime_at(
        utc_minute,
        &w_clock::schedule::FixedLocalOffset(offset_minutes),
    );
    let date = shifted.date;
    LocalDateTime {
        year: i32::from(date.year()),
        month: date.month(),
        day: date.day(),
        hour: shifted.hour(),
        minute: shifted.minute(),
        second: utc.wSecond as u8,
        millisecond: utc.wMilliseconds,
    }
}

fn fallback_system_offset_minutes() -> i32 {
    use windows_sys::Win32::System::Time::{
        GetTimeZoneInformation, TIME_ZONE_INFORMATION, TIME_ZONE_ID_INVALID,
    };
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;
    let mut info = TIME_ZONE_INFORMATION::default();
    let state = unsafe { GetTimeZoneInformation(&mut info) };
    if state == TIME_ZONE_ID_INVALID {
        return 0;
    }
    let bias = if state == TIME_ZONE_ID_DAYLIGHT {
        info.Bias.saturating_add(info.DaylightBias)
    } else {
        info.Bias.saturating_add(info.StandardBias)
    };
    bias.saturating_neg()
}

/// Convert a UTC SYSTEMTIME (as returned by GetSystemTime) to Unix minutes.
fn utc_minute_from_systemtime(utc: &SYSTEMTIME) -> Option<i64> {
    let date = ScheduleDate::new(utc.wYear, utc.wMonth as u8, utc.wDay as u8)?;
    if utc.wHour >= 24 || utc.wMinute >= 60 {
        return None;
    }
    Some(
        i64::from(date.ordinal()) * 1440
            + i64::from(utc.wHour) * 60
            + i64::from(utc.wMinute),
    )
}

/// Convert a local wall-clock reading to a UTC minute through the Windows time
/// zone rules. Used only when a substitute TimeSource (tests, --at) has no
/// direct UTC sample; the real SystemTimeSource always supplies GetSystemTime.
#[cfg(any(debug_assertions, test))]
fn utc_minute_from_local(local: &LocalDateTime) -> Option<i64> {
    if !(1..=9999).contains(&local.year)
        || local.month == 0
        || local.day == 0
        || local.hour >= 24
        || local.minute >= 60
    {
        return None;
    }
    let local_time = SYSTEMTIME {
        wYear: local.year as u16,
        wMonth: u16::from(local.month),
        wDayOfWeek: 0,
        wDay: u16::from(local.day),
        wHour: u16::from(local.hour),
        wMinute: u16::from(local.minute),
        wSecond: u16::from(local.second),
        wMilliseconds: local.millisecond,
    };
    let mut utc = SYSTEMTIME::default();
    let ok = unsafe {
        windows_sys::Win32::System::Time::TzSpecificLocalTimeToSystemTime(
            std::ptr::null(),
            &local_time,
            &mut utc,
        )
    };
    if ok == 0 {
        return None;
    }
    utc_minute_from_systemtime(&utc)
}

/// Sample of a substitute (tests, --at) source that only supplies local fields:
/// the UTC minute and offset are derived once from those same fields.
#[cfg(any(debug_assertions, test))]
fn time_sample_from_local(local: LocalDateTime) -> TimeSample {
    let utc_minute = utc_minute_from_local(&local)
        .or_else(|| local_minute_ordinal(&local))
        .unwrap_or(0);
    let offset_minutes = offset_minutes_from_local(&local, utc_minute).unwrap_or(0);
    TimeSample { local, utc_minute, offset_minutes }
}

/// Debug-build-only substitute used by a launch with `--at`: it returns the one
/// supplied local moment and never falls back to the system clock.
#[cfg(debug_assertions)]
#[derive(Debug, Clone, Copy)]
struct FixedTimeSource {
    now: LocalDateTime,
}

#[cfg(debug_assertions)]
impl TimeSource for FixedTimeSource {
    fn sample(&self) -> TimeSample {
        time_sample_from_local(self.now)
    }
}

/// Deterministic substitute for the OS clock, used only by unit tests.
#[cfg(test)]
#[derive(Debug)]
pub struct TestTimeSource {
    now: std::cell::Cell<LocalDateTime>,
}

#[cfg(test)]
impl TestTimeSource {
    // START_CONTRACT: TestTimeSource::new
    //   PURPOSE: Create a deterministic test clock at a chosen local moment.
    //   INPUTS: { now: LocalDateTime - initial fake reading }
    //   OUTPUTS: { TestTimeSource }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: TestTimeSource::new
    pub fn new(now: LocalDateTime) -> Self {
        Self {
            now: std::cell::Cell::new(now),
        }
    }

    // START_CONTRACT: TestTimeSource::set
    //   PURPOSE: Move the test clock to another local moment.
    //   INPUTS: { self: &TestTimeSource; now: LocalDateTime - new fake reading }
    //   OUTPUTS: { }
    //   SIDE_EFFECTS: changes later TestTimeSource::now results only
    // END_CONTRACT: TestTimeSource::set
    /// Move the fake clock, for example just across a minute boundary.
    pub fn set(&self, now: LocalDateTime) {
        self.now.set(now);
    }
}

#[cfg(test)]
impl TimeSource for TestTimeSource {
    fn sample(&self) -> TimeSample {
        time_sample_from_local(self.now.get())
    }
}

/// Everything a window repaint and its next minute timer are derived from:
/// one fresh source sample, its snapshot and the delay computed from that same sample.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RefreshedClock {
    local: LocalDateTime,
    snapshot: WeekSnapshot,
    delay: Duration,
    /// Genuine UTC minute of the same reading (DST-safe countdown base).
    utc_minute: i64,
    /// Offset east of UTC implied by the same reading.
    offset_minutes: i32,
}

/// One complete refresh for every wake path: startup, minute timer, late timer,
/// WM_TIMECHANGE, WM_POWERBROADCAST resume and WM_SETTINGCHANGE.
fn refresh_clock(source: &dyn TimeSource, demo_enabled: bool) -> Result<RefreshedClock, WeekError> {
    let sample = source.sample();
    let snapshot = WeekSnapshot::from_local_time(sample.local, demo_enabled)?;
    Ok(RefreshedClock {
        local: sample.local,
        snapshot,
        delay: delay_to_next_minute(&sample.local),
        utc_minute: sample.utc_minute,
        offset_minutes: sample.offset_minutes,
    })
}

// START_CONTRACT: delay_to_next_minute
//   PURPOSE: Compute the positive wall-clock delay from fresh local fields to the next local minute edge.
//   INPUTS: { local: &LocalDateTime - fresh reading, second in 0..=59, millisecond in 0..=999 }
//   OUTPUTS: { Duration - 60_000 - (second*1000 + millisecond) milliseconds, at least 1 ms }
//   SIDE_EFFECTS: none; the caller always recomputes from a fresh reading
// END_CONTRACT: delay_to_next_minute
pub fn delay_to_next_minute(local: &LocalDateTime) -> Duration {
    let elapsed = u64::from(local.second.min(59)) * 1000 + u64::from(local.millisecond.min(999));
    Duration::from_millis(60_000 - elapsed)
}

fn delay_millis(delay: Duration) -> u32 {
    let millis = delay.as_millis().clamp(1, 60_000);
    millis as u32
}

// START_CONTRACT: clamp_diameter_logical_px
//   PURPOSE: Keep the window diameter at or above the 400 logical px Paper minimum.
//   INPUTS: { diameter_logical_px: f32 - requested diameter, e.g. after a wheel step }
//   OUTPUTS: { f32 - finite value >= paper::MIN_DIAMETER_LOGICAL_PX }
//   SIDE_EFFECTS: none
// END_CONTRACT: clamp_diameter_logical_px
pub fn clamp_diameter_logical_px(diameter_logical_px: f32) -> f32 {
    if diameter_logical_px.is_finite() {
        diameter_logical_px.max(paper::MIN_DIAMETER_LOGICAL_PX)
    } else {
        paper::MIN_DIAMETER_LOGICAL_PX
    }
}

/// One mouse-wheel step in logical pixels: wheel-up grows, wheel-down shrinks,
/// and the result stays inside the Paper minimum and a safe allocation maximum.
fn zoom_diameter_logical_px(current: f32, wheel_delta: i32) -> f32 {
    let notches = (wheel_delta as f32 / WHEEL_DELTA as f32).clamp(-24.0, 24.0);
    let candidate = clamp_diameter_logical_px(current) * WHEEL_ZOOM_FACTOR.powf(notches);
    if candidate.is_finite() {
        candidate.clamp(
            paper::MIN_DIAMETER_LOGICAL_PX,
            MAX_DIAMETER_LOGICAL_PX,
        )
    } else if wheel_delta > 0 {
        MAX_DIAMETER_LOGICAL_PX
    } else {
        paper::MIN_DIAMETER_LOGICAL_PX
    }
}

/// Fields that change what the dial shows. Seconds are deliberately excluded: a
/// watchdog poll within the same local minute must not repaint or reset the timer.
fn visible_local_key(local: &LocalDateTime) -> (i32, u8, u8, u8, u8) {
    (local.year, local.month, local.day, local.hour, local.minute)
}

// START_CONTRACT: premultiplied_rgba_to_bgra
//   PURPOSE: Swap R and B of an owned Paper RGBA8 frame in place to the premultiplied BGRA8 byte order of a 32-bpp top-down GDI DIB section; a large frame needs no second buffer.
//   INPUTS: { pixels: &mut [u8] - tightly packed premultiplied RGBA8, length divisible by 4 }
//   OUTPUTS: { () - each pixel's R and B swapped, alpha unchanged }
//   SIDE_EFFECTS: mutates pixels in place; this conversion exists only in the Windows shell, never in M-PAPER
// END_CONTRACT: premultiplied_rgba_to_bgra
pub fn premultiplied_rgba_to_bgra(pixels: &mut [u8]) {
    debug_assert_eq!(pixels.len() % 4, 0, "RGBA buffer must be a whole number of pixels");
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
}

// ── Windows shell ───────────────────────────────────────────────────────────

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Report a startup or runtime error. Debug builds also have a console; a
/// release build is a GUI-subsystem process, so the dialog keeps the error visible.
fn report_error(message: &str) {
    eprintln!("w-clock: {message}");
    #[cfg(not(debug_assertions))]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let text = wide(&format!("W-Clock: {message}"));
        let caption = wide("W-Clock");
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Explain a recoverable warning to the user without changing the working set.
fn report_warning(message: &str) {
    eprintln!("w-clock: предупреждение: {message}");
    #[cfg(not(debug_assertions))]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MessageBoxW, MB_ICONWARNING, MB_OK,
        };
        let text = wide(&format!("W-Clock: {message}"));
        let caption = wide("W-Clock");
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONWARNING,
        );
    }
}

// ── schedule rings: overlay, warnings and previews ─────────────────────────

/// Countdown line of the centre caption for the selected ring.
fn countdown_state_line(countdown: &w_clock::schedule::Countdown) -> String {
    match countdown.until {
        Some(minutes) => {
            let verb = if countdown.active { "До конца" } else { "До начала" };
            format!("{verb}: {} ч {:02} мин", minutes / 60, minutes % 60)
        }
        None if countdown.active => "Бессрочно".to_owned(),
        None => "Неактивно".to_owned(),
    }
}

fn parse_ring_color(color: &str) -> Option<[u8; 3]> {
    let hex = color.strip_prefix('#')?;
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let channel = |range: std::ops::Range<usize>| u8::from_str_radix(&hex[range], 16).ok();
    Some([channel(0..2)?, channel(2..4)?, channel(4..6)?])
}

struct RingOverlayBuild {
    overlay: paper::RingOverlay,
    warnings: Vec<String>,
}

// START_CONTRACT: build_ring_overlay
//   PURPOSE: Build the renderer overlay (visible rings top-first plus the countdown caption) and the per-index calendar warnings for a list at one real UTC minute.
//   INPUTS: { list: &ScheduleList - validated complete list; local_monday: ScheduleDate - Monday of the shared dial week; utc_minute: i64 - genuine UTC minute; zone: &impl LocalOffset - system Windows zone rules }
//   OUTPUTS: { Result<RingOverlayBuild, String> - ring layers, optional caption, warnings aligned with list.rings }
//   SIDE_EFFECTS: none
// END_CONTRACT: build_ring_overlay
fn build_ring_overlay(
    list: &ScheduleList,
    local_monday: ScheduleDate,
    utc_minute: i64,
    zone: &impl LocalOffset,
) -> Result<RingOverlayBuild, String> {
    let mut layers = Vec::new();
    let mut warnings = Vec::with_capacity(list.rings.len());
    let mut caption = None;
    for (index, ring) in list.rings.iter().enumerate() {
        let rules = ScheduleRules::new(&ring.schedule);
        let projection = rules.project_week(local_monday, zone);
        warnings.push(projection.warning.message().unwrap_or_default());
        if !ring.visible {
            continue;
        }
        let color = parse_ring_color(&ring.color)
            .ok_or_else(|| format!("rings[{index}].color is not #RRGGBB"))?;
        layers.push(paper::RingLayer {
            color,
            thickness: ring.thickness,
            active_ranges: projection.segments,
        });
        if list.countdown == Some(index) {
            let state = rules.countdown(utc_minute);
            caption = Some(paper::RingCaption {
                name: ring.schedule.name.clone(),
                state: countdown_state_line(&state),
            });
        }
    }
    Ok(RingOverlayBuild {
        overlay: paper::RingOverlay { rings: layers, caption },
        warnings,
    })
}

// START_CONTRACT: calendar_warnings
//   PURPOSE: Give the schedule dialog one calendar coverage warning per list index (empty string when that ring's calendar covers the week).
//   INPUTS: { list: &ScheduleList; local_monday: ScheduleDate - shared dial Monday; zone: &impl LocalOffset - system Windows zone }
//   OUTPUTS: { Vec<String> - length == list.rings.len(), warnings[i] belongs to list.rings[i] }
//   SIDE_EFFECTS: none
// END_CONTRACT: calendar_warnings
pub(crate) fn calendar_warnings(
    list: &ScheduleList,
    local_monday: ScheduleDate,
    zone: &impl LocalOffset,
) -> Vec<String> {
    list.rings
        .iter()
        .map(|ring| {
            ScheduleRules::new(&ring.schedule)
                .project_week(local_monday, zone)
                .warning
                .message()
                .unwrap_or_default()
        })
        .collect()
}

/// Monday (as a schedule calendar date) of the local week a wall reading is in.
fn local_monday_of(local: &LocalDateTime) -> Option<ScheduleDate> {
    let year = u16::try_from(local.year).ok()?;
    let date = ScheduleDate::new(year, local.month, local.day)?;
    Some(schedule::week_monday(date))
}

/// Monday of the local week according to the window's own time source (it
/// honours the debug --at override). The dialog uses it to recompute calendar
/// warnings on the same week the window projects; None when the state is not
/// available or the local date is outside the supported civil calendar.
pub(crate) fn dialog_monday() -> Option<w_clock::schedule::Date> {
    with_state_mut(|state| local_monday_of(&state.source.sample().local)).flatten()
}

/// One complete rendered view built from a single fresh clock reading.
struct PreparedView {
    presentation: Presentation,
    /// Paper's measured layout of exactly this frame (ring bands, text, pointer).
    layout: paper::LayoutReport,
    /// Calendar projection of exactly this frame, including its separate
    /// instance index. None when the calendar is hidden or no view exists.
    calendar: Option<Arc<CalendarProjection>>,
    /// Coordinator view version this frame was decided from (0 = none yet).
    /// It is kept even when the projection is hidden so a zone mismatch or an
    /// explained refusal does not cause a refresh loop.
    calendar_view_version: u64,
    local: LocalDateTime,
    /// Local wall-clock second inside the displayed Monday-based dial week,
    /// including the seconds inside the minute. Part of the same one-frame
    /// publication that T-010 uses for DATE countdowns.
    local_second: u32,
    delay: Duration,
    utc_minute: i64,
    /// Genuine UTC second of this reading (utc_minute * 60 + local.second).
    utc_second: i64,
    /// Offset east of UTC implied by the same reading; a fresh tooltip sample
    /// in another offset is not allowed to reinterpret this frame.
    offset_minutes: i32,
    warnings: Vec<String>,
    zone_failed: bool,
    /// Verified calendar week for this frame, or the reason the calendar
    /// projection is hidden.  Schedule rings keep using their Windows offsets.
    calendar_zone: CalendarZoneState,
}

impl PreparedView {
    /// Whether this frame draws at least one calendar layer. Only such a
    /// successful present changes the layered surface to contain a calendar.
    fn shows_calendar(&self) -> bool {
        self.calendar
            .as_ref()
            .is_some_and(|projection| !projection.layers.is_empty())
    }
}

/// Presenting decision for a successful prepared frame. While minimized the
/// costly main present is normally skipped — unless the window is hidden in
/// recovery: before giving it back to the taskbar (still minimized) its
/// surface must be refreshed.
fn refresh_must_present(is_iconic: bool, was_hidden: bool) -> bool {
    !is_iconic || was_hidden
}

/// What to do with the window after a successful present that follows a
/// recovery hide. A minimized window is never restored here: it only gets its
/// taskbar presence back in the minimized state, so the user keeps the normal
/// restore path and no old surface is revealed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryShow {
    None,
    Normal,
    Minimized,
}

fn recovery_show_after_present(was_hidden: bool, is_iconic: bool) -> RecoveryShow {
    if !was_hidden {
        RecoveryShow::None
    } else if is_iconic {
        RecoveryShow::Minimized
    } else {
        RecoveryShow::Normal
    }
}

/// Everything the window shows from one adopted frame: pixels, Paper layout,
/// the calendar projection (with its index) and the coordinator view version.
/// It is created and replaced as one value, so a consumer can never pair a
/// frame of one version with the layout or index of another. Preview, hover
/// and DWM all read this one publication.
struct PublishedView {
    presentation: Presentation,
    layout: paper::LayoutReport,
    calendar: Option<Arc<CalendarProjection>>,
    calendar_view_version: u64,
    /// The genuine UTC minute of exactly this frame (Unix minute); the exact
    /// second is in `utc_second`. Tooltip countdowns use a fresh same-zone/
    /// same-week sample for seconds and fall back to these stored frame values;
    /// the layout, projection and index always come from this publication.
    utc_minute: i64,
    /// Genuine UTC second of exactly this frame (Unix epoch seconds).
    utc_second: i64,
    /// Local wall-clock second in this frame's dial week (for DATE countdowns).
    local_second: u32,
    /// Offset east of UTC implied by the same frame reading.
    offset_minutes: i32,
}

impl std::ops::Deref for PublishedView {
    type Target = Presentation;

    fn deref(&self) -> &Presentation {
        &self.presentation
    }
}

/// Validate the square RGBA frame from the renderer and convert it to the shell's premultiplied BGRA.
/// The measured layout is returned with it; both belong to the same rendered frame.
fn frame_to_presentation(
    mut frame: paper::RenderFrame,
    what: &str,
) -> Result<(Presentation, paper::LayoutReport), String> {
    if frame.width_px != frame.height_px {
        return Err(format!(
            "{what} returned a non-square frame {}x{}",
            frame.width_px, frame.height_px
        ));
    }
    let expected = (frame.width_px as usize)
        .checked_mul(frame.height_px as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| format!("{what} frame is too large"))?;
    if frame.pixels.len() != expected {
        return Err(format!(
            "{what} returned {} bytes for a {}x{} frame",
            frame.pixels.len(),
            frame.width_px,
            frame.height_px
        ));
    }
    // Convert the owned pixel buffer in place: a 16384-pixel frame is about
    // 1 GiB and must never be duplicated by with_capacity/to_vec.
    premultiplied_rgba_to_bgra(&mut frame.pixels);
    Ok((
        Presentation {
            width: frame.width_px,
            height: frame.height_px,
            bgra: frame.pixels,
        },
        frame.layout,
    ))
}

// START_CONTRACT: prepare_view_with
//   PURPOSE: Read the clock once and build the full ring-aware frame and metadata for a candidate list without mutating window state.
//   INPUTS: { renderer: &paper::Renderer - bound to the target DPI; diameter_logical_px: f32 - base dial diameter; source: &dyn TimeSource; demo_enabled: bool; list: &ScheduleList; show_week_arc: bool - false hides only the red elapsed-week arc; zone_cache: &CalendarZoneCache - per-window verified-week cache }
//   OUTPUTS: { Result<PreparedView, String> - frame, fresh local time/delay, UTC minute, per-index warnings, zone-failure flag and the calendar-zone state or hidden reason }
//   SIDE_EFFECTS: reads the time source and the Windows time zone; may re-verify and remember the calendar week in zone_cache; no disk mutation
// END_CONTRACT: prepare_view_with
// ---- unified local + calendar ring order ----------------------------------

/// Deterministic content hash for an order token (never a HashMap-default
/// hasher): two independently seeded 64-bit FNV-1a streams over the parts.
fn ring_order_hash(parts: &[&str]) -> String {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for part in parts {
        for byte in part.as_bytes() {
            h1 ^= u64::from(*byte);
            h1 = h1.wrapping_mul(0x100000001b3);
            h2 ^= u64::from(*byte);
            h2 = h2.wrapping_mul(0x9e3779b97f4a7c15).rotate_left(5);
        }
        h1 ^= 0xff;
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 ^= 0x9e;
        h2 = h2.wrapping_mul(0x9e3779b97f4a7c15);
    }
    format!("{h1:016x}{h2:016x}")
}

/// Stable identity of a LOCAL ring for the unified order: a hash of the
/// validated schedule document only. Colour, thickness and visibility are
/// deliberately excluded, so editing them does not move/lose the ring.
fn local_ring_order_token(ring: &Ring) -> String {
    let document = serde_json::to_string(&ring.schedule).unwrap_or_default();
    format!("l:{}", ring_order_hash(&[&document]))
}

/// Tokens for all local rings in list order (hidden rings included).
pub(crate) fn local_ring_order_tokens(list: &ScheduleList) -> Vec<String> {
    list.rings.iter().map(local_ring_order_token).collect()
}

fn yandex_order_token(login: &str, principal: &str, href: &str) -> String {
    format!("y:{}", ring_order_hash(&[login, principal, href]))
}

fn google_order_token(sub: &str, calendar_id: &str) -> String {
    format!("g:{}", ring_order_hash(&[sub, calendar_id]))
}

/// Tokens of the calendar appearance draft rows, in the default draft order:
/// Yandex collections first, then Google calendars. Uses only durable
/// identity fields (login+principal+href, sub+calendarId), never the
/// transient ProfileId or the session generation.
pub(crate) fn calendar_draft_order_tokens(calendar: &CalendarAppearanceDraft) -> Vec<String> {
    let mut tokens = Vec::new();
    for row in &calendar.collections {
        tokens.push(yandex_order_token(
            row.key.login(),
            row.principal.as_ref().map(|url| url.as_str()).unwrap_or(""),
            row.href.as_str(),
        ));
    }
    for row in &calendar.google_collections {
        if let crate::calendar_sync::identity::CalendarCollectionKey::Google(key) =
            &row.target.collection
        {
            tokens.push(google_order_token(
                key.account().sub().as_str(),
                key.calendar_id().as_str(),
            ));
        }
    }
    tokens
}

/// Token of one projected calendar layer, resolved through its durable view
/// identity. The Yandex ProfileId is only a lookup key here; the token itself
/// is the durable login+principal+href triple.
fn calendar_layer_order_token(
    view: &CalendarView,
    id: &crate::calendar_sync::projection::CalendarLayerId,
) -> Option<String> {
    match id {
        crate::calendar_sync::projection::CalendarLayerId::Yandex { profile, calendar } => {
            let profile_view = view.profile(*profile)?;
            Some(yandex_order_token(
                profile_view.key.login(),
                profile_view.principal.as_ref().map(|url| url.as_str()).unwrap_or(""),
                calendar.as_str(),
            ))
        }
        crate::calendar_sync::projection::CalendarLayerId::Google(key) => Some(google_order_token(
            key.account().sub().as_str(),
            key.calendar_id().as_str(),
        )),
    }
}

/// Reorder the built local+calendar stack by the persisted unified order.
/// Unknown/new tokens are appended in default order, missing/stale tokens are
/// ignored. After the permutation every layer_index in the projection
/// (layers, instances, index.layers) is remapped to the same position as the
/// Paper layout's ring band, so hit-test/tooltip/pin/wheel stay consistent.
/// Returns true when the order actually changed.
fn apply_unified_ring_order(
    list: &ScheduleList,
    view: &CalendarView,
    overlay: &mut Vec<paper::RingLayer>,
    projection: &mut crate::calendar_sync::projection::CalendarProjection,
    ring_order: &[String],
) -> bool {
    if ring_order.is_empty() {
        return false;
    }
    let local_count = projection.local_layer_count;
    if local_count > overlay.len() || overlay.len() - local_count != projection.layers.len() {
        return false;
    }
    let local_tokens = local_ring_order_tokens(list);
    let mut tokens: Vec<String> = Vec::with_capacity(overlay.len());
    for (index, ring) in list.rings.iter().enumerate() {
        if ring.visible {
            tokens.push(local_tokens.get(index).cloned().unwrap_or_default());
        }
    }
    if tokens.len() != local_count {
        return false;
    }
    // project() emits the calendar layers in ascending layer_index order.
    let mut layers_by_index: Vec<&crate::calendar_sync::projection::CalendarLayerProjection> =
        projection.layers.iter().collect();
    layers_by_index.sort_by_key(|layer| layer.layer_index);
    for layer in layers_by_index {
        tokens.push(calendar_layer_order_token(view, &layer.id).unwrap_or_else(|| {
            format!("?{}", layer.layer_index)
        }));
    }
    if tokens.len() != overlay.len() {
        return false;
    }
    let mut used = vec![false; tokens.len()];
    let mut permutation: Vec<usize> = Vec::with_capacity(tokens.len());
    for wanted in ring_order {
        if let Some(index) = (0..tokens.len()).find(|&i| !used[i] && tokens[i] == *wanted) {
            used[index] = true;
            permutation.push(index);
        }
    }
    for (index, was_used) in used.iter().enumerate() {
        if !was_used {
            permutation.push(index);
        }
    }
    if permutation.iter().enumerate().all(|(new, old)| new == *old) {
        return false;
    }
    let old_rings = std::mem::take(overlay);
    *overlay = permutation.iter().map(|&old| old_rings[old].clone()).collect();
    let mut new_index_of_old = vec![0usize; old_rings.len()];
    for (new_index, &old_index) in permutation.iter().enumerate() {
        new_index_of_old[old_index] = new_index;
    }
    for layer in &mut projection.layers {
        layer.layer_index = new_index_of_old[layer.layer_index];
    }
    for instance in &mut projection.instances {
        instance.layer_index = new_index_of_old[instance.layer_index];
    }
    for layer in &mut projection.index.layers {
        layer.layer_index = new_index_of_old[layer.layer_index];
    }
    projection.layers.sort_by_key(|layer| layer.layer_index);
    projection.index.layers.sort_by_key(|layer| layer.layer_index);
    true
}

fn prepare_view_with_appearance_ordered(
    renderer: &paper::Renderer,
    diameter_logical_px: f32,
    source: &dyn TimeSource,
    demo_enabled: bool,
    list: &ScheduleList,
    show_week_arc: bool,
    zone_cache: &CalendarZoneCache,
    zone_probe: &dyn WindowsTimeZoneProbe,
    calendar_view: Option<&CalendarView>,
    calendar_appearance: CalendarAppearance,
    appearance_draft: Option<&CalendarAppearanceDraft>,
    ring_order: &[String],
) -> Result<PreparedView, String> {
    list.validate().map_err(|error| error.to_string())?;
    let refresh = refresh_clock(source, demo_enabled).map_err(|error| error.to_string())?;
    let monday = local_monday_of(&refresh.local)
        .ok_or_else(|| "the local date is outside the supported civil calendar".to_owned())?;
    let zone = SystemLocalOffset::current();
    let mut built = build_ring_overlay(list, monday, refresh.utc_minute, &zone)?;
    let zone_failed = zone.take_failure();
    let calendar_zone = calendar_zone_for_frame(zone_cache, zone_probe, monday, &refresh);

    // The calendar layers are projected with local_layer_count offset, then
    // the optional saved unified ring order interleaves local and calendar
    // layers by stable tokens (apply_unified_ring_order). The count includes
    // local layers that are visible but empty for this week (Paper lets an
    // empty layer take no space but keeps its index). The centre caption stays
    // the local schedule caption: the projection never carries or replaces one.
    // The dialog draft is applied only to this local copy of the fresh view:
    // it changes visibility/style/options for this frame, never the store, the
    // coordinator view or any sync/cache state.
    let effective_view = calendar_view.map(|view| match appearance_draft {
        Some(draft) => view.with_appearance_draft(draft),
        None => view.clone(),
    });
    let local_layer_count = built.overlay.rings.len();
    let mut calendar_projection = None;
    let calendar_view_version = calendar_view.map(|view| view.version).unwrap_or(0);
    if let Some(view) = &effective_view {
        if let Ok(verified_zone) = &calendar_zone {
            // project() itself refuses a view whose bound zone is missing or a
            // different version: an old week's data can never reach a frame
            // built for the freshly verified week.
            if let Ok(mut projected) = crate::calendar_sync::projection::project(
                view,
                verified_zone,
                local_layer_count,
                |profile, collection| view.style_for(profile, collection).into(),
            ) {
                built
                    .overlay
                    .rings
                    .extend(projected.layers.iter().map(|layer| layer.ring.clone()));
                apply_unified_ring_order(
                    list,
                    view,
                    &mut built.overlay.rings,
                    &mut projected,
                    ring_order,
                );
                calendar_projection = Some(Arc::new(projected));
            }
        }
    }

    // One shared Paper calculation for every path (main frame, hover, DPI,
    // local schedule preview and the calendar-safe fallback): the real gap and
    // Inside/Outside weekday field, never the old default-only renderer.
    let paper_options = calendar_appearance.paper_options();
    let frame = renderer
        .render_with_options(
            &refresh.snapshot,
            diameter_logical_px,
            &built.overlay,
            show_week_arc,
            &paper_options,
        )
        .map_err(|error| error.to_string())?;
    let (presentation, layout) = frame_to_presentation(frame, "renderer")?;
    Ok(PreparedView {
        presentation,
        layout,
        calendar: calendar_projection,
        calendar_view_version,
        local: refresh.local,
        local_second: u32::from(refresh.snapshot.minute_of_week) * 60
            + u32::from(refresh.local.second.min(59)),
        delay: refresh.delay,
        utc_minute: refresh.utc_minute,
        utc_second: refresh.utc_minute.saturating_mul(60)
            + i64::from(refresh.local.second.min(59)),
        offset_minutes: refresh.offset_minutes,
        warnings: built.warnings,
        zone_failed,
        calendar_zone,
    })
}
/// Compatibility wrapper: callers without an explicit ring order use the
/// default local-then-calendar stack.
fn prepare_view_with_appearance(
    renderer: &paper::Renderer,
    diameter_logical_px: f32,
    source: &dyn TimeSource,
    demo_enabled: bool,
    list: &ScheduleList,
    show_week_arc: bool,
    zone_cache: &CalendarZoneCache,
    zone_probe: &dyn WindowsTimeZoneProbe,
    calendar_view: Option<&CalendarView>,
    calendar_appearance: CalendarAppearance,
    appearance_draft: Option<&CalendarAppearanceDraft>,
) -> Result<PreparedView, String> {
    prepare_view_with_appearance_ordered(
        renderer,
        diameter_logical_px,
        source,
        demo_enabled,
        list,
        show_week_arc,
        zone_cache,
        zone_probe,
        calendar_view,
        calendar_appearance,
        appearance_draft,
        &[],
    )
}

/// Compatibility wrapper for callers/tests that use the default saved view
/// appearance and no draft. Production paths call the full function above so
/// the shared gap/Inside-Outside/visibility/style are always explicit.
#[cfg(test)]
fn prepare_view_with(
    renderer: &paper::Renderer,
    diameter_logical_px: f32,
    source: &dyn TimeSource,
    demo_enabled: bool,
    list: &ScheduleList,
    show_week_arc: bool,
    zone_cache: &CalendarZoneCache,
    zone_probe: &dyn WindowsTimeZoneProbe,
    calendar_view: Option<&CalendarView>,
) -> Result<PreparedView, String> {
    let appearance = calendar_view
        .map(|view| view.appearance)
        .unwrap_or_default();
    prepare_view_with_appearance(
        renderer,
        diameter_logical_px,
        source,
        demo_enabled,
        list,
        show_week_arc,
        zone_cache,
        zone_probe,
        calendar_view,
        appearance,
        None,
    )
}

/// The calendar projection may use a week only when the cached Windows->IANA
/// binding verified it and its offset agrees with this frame's own UTC sample.
/// Otherwise the state is an explained refusal: no old offset is reused and
/// the schedule rings are unaffected.
fn calendar_zone_for_frame(
    zone_cache: &CalendarZoneCache,
    zone_probe: &dyn WindowsTimeZoneProbe,
    monday: ScheduleDate,
    refresh: &RefreshedClock,
) -> CalendarZoneState {
    match zone_cache.update(zone_probe, monday) {
        Ok(zone) => match zone.offset_minutes_at(refresh.utc_minute) {
            Some(expected) if expected == refresh.offset_minutes => Ok(zone),
            Some(expected) => Err(ZoneUnavailable::frame_offset_mismatch(
                refresh.utc_minute,
                expected,
                refresh.offset_minutes,
            )),
            None => Err(ZoneUnavailable::frame_offset_unconfirmed(
                refresh.utc_minute,
                refresh.offset_minutes,
            )),
        },
        Err(error) => Err(error),
    }
}

struct Presentation {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

struct ShellState {
    source: Box<dyn TimeSource>,
    demo_enabled: bool,
    diameter_logical_px: f32,
    dpi: u32,
    font_bytes: Vec<u8>,
    renderer: paper::Renderer,
    /// Last successfully saved list (or the first-run starter).
    saved: ScheduleList,
    /// Draft currently shown by preview_rings; None shows the saved list.
    preview: Option<ScheduleList>,
    /// Independent visibility of the red elapsed-week arc (saved in week-arc.json).
    show_week_arc: bool,
    /// Storage boundary used by commit_rings; None in --demo (isolated).
    storage: Option<Storage>,
    local: Option<LocalDateTime>,
    delay: Option<Duration>,
    /// Real UTC minute of the last successful view (DST-safe countdown base).
    utc_minute: Option<i64>,
    /// True after a SystemLocalOffset lookup failure was already reported.
    zone_warning_active: bool,
    /// Per-index calendar warnings of the last adopted view.
    warnings: Vec<String>,
    /// Dialog-owned appearance draft shown by every renderer path (main frame,
    /// hover, DPI and local schedule preview) over the fresh current view. It
    /// is never saved, never mutates the coordinator view and is dropped whole
    /// on cancel/close.
    calendar_appearance_draft: Option<CalendarAppearanceDraft>,
    /// Persisted unified local+calendar ring order tokens (Storage ring-order.json).
    ring_order: Vec<String>,
    /// Dialog-owned unified order installed together with preview_rings.
    preview_ring_order: Option<Vec<String>>,
    /// Cached Windows->IANA calendar week. Unavailable hides only the calendar
    /// projection; schedule rings keep their own Windows-offset projection.
    calendar_zone: CalendarZoneCache,
    /// Calendar projection state of the last adopted frame: a verified week or
    /// the explained reason it is hidden. Later display code reads this.
    calendar_zone_state: Option<CalendarZoneState>,
    /// Window-side calendar bridge. None in --demo (the demo never resolves the
    /// vault path, never starts a coordinator and never touches the network).
    calendar: Option<CalendarWindow>,
    /// Test seam: a fixed immutable view standing in for the coordinator view,
    /// so main preview/layout tests can carry calendar rings without a worker.
    #[cfg(test)]
    calendar_view_override: Option<Arc<CalendarView>>,
    /// True after a calendar-safe fallback could not even present a safe
    /// frame: the window is hidden until a later refresh succeeds.
    calendar_hidden: bool,
    /// Whether the REAL layered-window surface (the last successful
    /// UpdateLayeredWindow) was presented with calendar layers. It changes
    /// only on a successful present — never by adopt_view when presentation
    /// was skipped (IsIconic) or failed. Failure paths use it because the
    /// adopted frame alone can already be local while Windows still shows the
    /// old calendar pixels.
    surface_has_calendar: bool,
    /// Highest coordinator view version this window already *attempted*:
    /// handled (the attempt failed) or published (it is the frame on screen).
    /// It is deliberately separate from the published version stored in the
    /// frame: a failed attempt must not be re-posted immediately in a loop,
    /// only a genuinely newer view is handled at once, while the minute timer
    /// retries the same version.
    calendar_handled_version: u64,
    /// One atomic publication: pixels, Paper layout, calendar projection with
    /// its index, and the coordinator view version of exactly this frame.
    frame: Option<PublishedView>,
    minimized: bool,
    hover_hwnd: HWND,
    hover_visible: bool,
    hover_dpi: u32,
    hover_point: Option<POINT>,
    hover_ticks: u32,
    hover_checked: bool,
    hover_match: bool,
    hover_suppressed: bool,
    hover_foreign: bool,
    hover_invalidated: bool,
    /// T-010: native Windows tooltip for calendar bands of the main clock. It
    /// is separate from the taskbar hover preview above and is shown only from
    /// the single PublishedView (layout + projection of the same frame).
    calendar_tooltip_hwnd: HWND,
    calendar_tooltip_visible: bool,
    calendar_tooltip_content: Option<CalendarTooltip>,
    calendar_tooltip_anchor: Option<CalendarLayerId>,
    calendar_tooltip_second: Option<u32>,
    calendar_tooltip_scroll: usize,
    calendar_tooltip_position: Option<POINT>,
    calendar_tooltip_timer: bool,
    /// T-001 click pin: after a left click on an active calendar segment the
    /// card stays put. Hover moves/leave no longer hide or replace it; the
    /// poll timer rebuilds the same anchor identity. Cleared by every hide.
    calendar_tooltip_pinned: bool,
    fatal: bool,
    exit_code: i32,
}

impl ShellState {
    fn set_dpi(&mut self, dpi: u32) -> Result<(), String> {
        if dpi == 0 || dpi == self.dpi {
            return Ok(());
        }
        let renderer = paper::Renderer::new(self.font_bytes.clone(), dpi)
            .map_err(|error| error.to_string())?;
        self.dpi = dpi;
        self.renderer = renderer;
        Ok(())
    }

    /// Re-read the source and build the complete ring-aware view for the
    /// current view (preview draft if active) without mutating any state.
    fn prepare_view(&self) -> Result<PreparedView, String> {
        self.prepare_view_for(self.active_list(), self.diameter_logical_px)
    }

    fn effective_ring_order(&self) -> &[String] {
        self.preview_ring_order.as_deref().unwrap_or(&self.ring_order)
    }

    fn prepare_view_for(&self, list: &ScheduleList, diameter: f32) -> Result<PreparedView, String> {
        let ring_order = self.effective_ring_order().to_vec();
        self.prepare_view_for_with_appearance(
            list,
            diameter,
            self.calendar_appearance_draft.as_ref(),
            &ring_order,
        )
    }

    /// Prepare a candidate frame with an explicit appearance draft override.
    /// A supplied draft is used instead of the installed state draft; passing
    /// None therefore validates the saved appearance. The fresh coordinator
    /// view is read for every call, never a cached snapshot of it.
    fn prepare_view_for_with_appearance(
        &self,
        list: &ScheduleList,
        diameter: f32,
        appearance_draft: Option<&CalendarAppearanceDraft>,
        ring_order: &[String],
    ) -> Result<PreparedView, String> {
        // --demo is the original dial: every render path ignores saved and
        // draft rings, even if some state somehow carries them.
        let list = if self.demo_enabled { self.active_list() } else { list };
        let view = self.calendar_view();
        let appearance = appearance_draft
            .map(|draft| draft.appearance)
            .or_else(|| view.as_ref().map(|view| view.appearance))
            .unwrap_or_default();
        let prepared = prepare_view_with_appearance_ordered(
            &self.renderer,
            diameter,
            self.source.as_ref(),
            self.demo_enabled,
            list,
            self.show_week_arc,
            &self.calendar_zone,
            &SystemWindowsZone,
            view.as_deref(),
            appearance,
            appearance_draft,
            ring_order,
        )?;
        self.sync_calendar_zone(&prepared.calendar_zone);
        Ok(prepared)
    }

    /// Build a frame with an explicitly chosen renderer (DPI change) and the
    /// same calendar input the ordinary path uses. The zone binding is sent
    /// back to the coordinator, never waited for.
    fn prepare_with_renderer(
        &self,
        renderer: &paper::Renderer,
        diameter: f32,
    ) -> Result<PreparedView, String> {
        let view = self.calendar_view();
        let appearance_draft = self.calendar_appearance_draft.as_ref();
        let appearance = appearance_draft
            .map(|draft| draft.appearance)
            .or_else(|| view.as_ref().map(|view| view.appearance))
            .unwrap_or_default();
        let ring_order = self.effective_ring_order().to_vec();
        let prepared = prepare_view_with_appearance_ordered(
            renderer,
            diameter,
            self.source.as_ref(),
            self.demo_enabled,
            self.active_list(),
            self.show_week_arc,
            &self.calendar_zone,
            &SystemWindowsZone,
            view.as_deref(),
            appearance,
            appearance_draft,
            &ring_order,
        )?;
        self.sync_calendar_zone(&prepared.calendar_zone);
        Ok(prepared)
    }

    /// A frame with no calendar layer at all. Used only after a refresh or a
    /// presentation failure: stale calendar data must disappear even when the
    /// normal frame cannot be built or shown.
    fn prepare_safe_view(&self) -> Result<PreparedView, String> {
        let view = self.calendar_view();
        let appearance = self
            .calendar_appearance_draft
            .as_ref()
            .map(|draft| draft.appearance)
            .or_else(|| view.as_ref().map(|view| view.appearance))
            .unwrap_or_default();
        let mut prepared = prepare_view_with_appearance(
            &self.renderer,
            self.diameter_logical_px,
            self.source.as_ref(),
            self.demo_enabled,
            self.active_list(),
            self.show_week_arc,
            &self.calendar_zone,
            &SystemWindowsZone,
            None,
            appearance,
            None,
        )?;
        // Anchor the safe frame to the current view version so the watchdog
        // does not spin; the minute timer and any newer view retry normally.
        if let Some(view) = view {
            prepared.calendar_view_version = view.version;
        }
        self.sync_calendar_zone(&prepared.calendar_zone);
        Ok(prepared)
    }

    /// Latest immutable coordinator view (None until the async start ends).
    fn calendar_view(&self) -> Option<Arc<CalendarView>> {
        if self.demo_enabled {
            return None;
        }
        #[cfg(test)]
        if let Some(view) = &self.calendar_view_override {
            return Some(view.clone());
        }
        self.calendar.as_ref()?.view()
    }

    fn sync_calendar_zone(&self, state: &CalendarZoneState) {
        if let Some(calendar) = &self.calendar {
            calendar.sync_zone(state);
        }
    }

    /// A coordinator view newer than everything this window already
    /// attempted. "Handled" is not "published": a failed attempt advances
    /// here without claiming that anything new is on screen. That stops the
    /// watchdog from re-posting the same failed version in a loop; only a
    /// genuinely newer view (or the minute timer) retries.
    fn calendar_view_due(&self) -> bool {
        match self.calendar_view() {
            Some(view) => view.version > self.calendar_handled_version,
            None => false,
        }
    }

    /// Record a successful UpdateLayeredWindow result: this is what the real
    /// surface now holds. It is the only place surface_has_calendar changes.
    fn note_surface_presented(&mut self, shows_calendar: bool) {
        self.surface_has_calendar = shows_calendar;
    }

    /// True when the REAL layered-window surface or the adopted frame may
    /// contain calendar layers. Failure paths must use this, not the frame
    /// alone: adopting a local frame while minimized skips present_layered,
    /// while the surface still shows the old calendar pixels.
    fn calendar_surface_at_risk(&self) -> bool {
        self.surface_has_calendar
            || self.frame.as_ref().is_some_and(|frame| {
                frame
                    .calendar
                    .as_ref()
                    .is_some_and(|projection| !projection.layers.is_empty())
            })
    }

    /// The calendar view version actually PUBLISHED in the shown frame (0
    /// before the first frame). It is distinct from calendar_handled_version:
    /// a failed refresh advances only the handled version, never this one.
    fn calendar_applied_version(&self) -> u64 {
        self.frame
            .as_ref()
            .map_or(0, |frame| frame.calendar_view_version)
    }

    /// Tell the coordinator that time may have advanced; queue refusal is
    /// picked up by the watchdog through retry_pending.
    fn calendar_tick(&self) {
        if let Some(calendar) = &self.calendar {
            calendar.tick();
        }
    }

    /// Wake the calendar bridge: every outstanding answer (Yandex or Google,
    /// including a token refresh) becomes stale and due accounts are scheduled
    /// at once. A full mailbox is retried by the watchdog's wake_retry slot.
    fn calendar_wake(&self) {
        if let Some(calendar) = &self.calendar {
            calendar.wake();
        }
    }

    /// Retry bounded-queue refusals and service a missed notification. The
    /// watchdog is the loss-free fallback for a failed PostMessage.
    fn calendar_watchdog(&self) {
        if let Some(calendar) = &self.calendar {
            calendar.retry_pending();
        }
    }

    /// Synchronously stop calendar delivery before the HWND is destroyed.
    fn close_calendar(&mut self) {
        if let Some(calendar) = self.calendar.take() {
            calendar.close();
        }
    }

    /// T-010 seam: the projection (including its separate instance index) of
    /// the frame currently on screen, with the same view version as the
    /// pixels and the layout of that frame.
    #[allow(dead_code)]
    fn displayed_calendar(&self) -> Option<&CalendarProjection> {
        self.frame.as_ref()?.calendar.as_deref()
    }

    /// T-010 seam: the measured Paper band of an absolute shared-overlay
    /// layer (local and calendar layers share this one geometry).
    #[allow(dead_code)]
    fn displayed_band(&self, layer_index: usize) -> Option<&paper::RingLayout> {
        self.frame.as_ref()?.layout.band_for_layer(layer_index)
    }

    /// T-008 seam: the coordinator handle for the account dialog. The dialog
    /// sends commands through it and reads its immutable view; it never sees
    /// the vault, a password or a network client.
    #[allow(dead_code)]
    fn calendar_coordinator(
        &self,
    ) -> Option<Arc<crate::calendar_sync::coordinator::CalendarCoordinator>> {
        self.calendar.as_ref()?.coordinator()
    }

    fn active_list(&self) -> &ScheduleList {
        if self.demo_enabled {
            // --demo never reads the user's list and never renders rings.
            static EMPTY_DEMO_LIST: std::sync::OnceLock<ScheduleList> =
                std::sync::OnceLock::new();
            return EMPTY_DEMO_LIST.get_or_init(ScheduleList::new);
        }
        self.preview.as_ref().unwrap_or(&self.saved)
    }

    fn note_zone_failure(&mut self, failed: bool) {
        if failed {
            if !self.zone_warning_active {
                self.zone_warning_active = true;
                eprintln!("w-clock: не удалось определить смещение системного часового пояса Windows; используется смещение из последней успешной проверки");
            }
        } else {
            self.zone_warning_active = false;
        }
    }

    /// Adopt a successfully prepared view for a saved-set refresh. The frame,
    /// its Paper layout, the calendar projection/index and the view version
    /// are stored as one PublishedView value: no partial combination exists.
    fn adopt_view(&mut self, prepared: PreparedView) {
        self.note_zone_failure(prepared.zone_failed);
        self.note_calendar_zone(prepared.calendar_zone);
        self.local = Some(prepared.local);
        self.utc_minute = Some(prepared.utc_minute);
        self.delay = Some(prepared.delay);
        self.warnings = prepared.warnings;
        let version = prepared.calendar_view_version;
        self.frame = Some(PublishedView {
            presentation: prepared.presentation,
            layout: prepared.layout,
            calendar: prepared.calendar,
            calendar_view_version: version,
            utc_minute: prepared.utc_minute,
            utc_second: prepared.utc_second,
            local_second: prepared.local_second,
            offset_minutes: prepared.offset_minutes,
        });
        // A shown frame also handles the view version it was built from.
        self.calendar_handled_version = self.calendar_handled_version.max(version);
    }

    /// Forget the last verified calendar week before a wake/time/setting
    /// refresh, so a failed new frame cannot keep exposing the old week.
    fn invalidate_calendar_zone(&mut self) {
        self.calendar_zone.invalidate();
        self.calendar_zone_state = None;
    }

    /// Remember the calendar projection state and explain a newly hidden
    /// projection once. Only the calendar layer is hidden; the frame and the
    /// schedule rings were already rendered successfully.
    fn note_calendar_zone(&mut self, state: CalendarZoneState) {
        let was_hidden = self
            .calendar_zone_state
            .as_ref()
            .is_some_and(|state| state.is_err());
        if let Err(error) = &state {
            if !was_hidden {
                eprintln!("w-clock: календарная проекция скрыта: {}", error.reason());
            }
        }
        self.calendar_zone_state = Some(state);
    }

    /// Adopt a successfully prepared view for a preview draft.
    fn adopt_preview(&mut self, draft: &ScheduleList, prepared: PreparedView) {
        self.preview = Some(draft.clone());
        self.adopt_view(prepared);
    }

    /// Install one successfully presented rings-dialog preview: both the local
    /// schedule draft and the calendar appearance draft become the shell's
    /// truth for every renderer path until cancel or a confirmed save.
    fn adopt_rings_preview(
        &mut self,
        draft: &ScheduleList,
        calendar: Option<&CalendarAppearanceDraft>,
        ring_order: &[String],
        prepared: PreparedView,
    ) {
        self.calendar_appearance_draft = calendar.cloned();
        self.preview_ring_order = Some(ring_order.to_vec());
        self.adopt_preview(draft, prepared);
    }

    /// Leave preview mode: the saved set is the only truth again.
    fn cancel_preview(&mut self) {
        self.preview = None;
        self.preview_ring_order = None;
    }

    /// Render a fresh live dial for the separate hover preview at the target
    /// monitor DPI, with the active ring overlay. No main-window state changes.
    fn preview_presentation(&self, dpi: u32, diameter: f32) -> Result<Presentation, String> {
        let renderer = paper::Renderer::new(self.font_bytes.clone(), dpi)
            .map_err(|error| error.to_string())?;
        let prepared = self.prepare_with_renderer(&renderer, diameter)?;
        Ok(prepared.presentation)
    }
}

thread_local! {
    static WINDOW_STATE: RefCell<Option<ShellState>> = RefCell::new(None);
}

fn with_state_mut<R>(f: impl FnOnce(&mut ShellState) -> R) -> Option<R> {
    WINDOW_STATE.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        guard.as_mut().map(f)
    })
}

struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { ReleaseDC(std::ptr::null_mut(), self.0) };
        }
    }
}

struct MemoryDc(HDC);
impl Drop for MemoryDc {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { DeleteDC(self.0) };
        }
    }
}

struct OwnedBitmap(HBITMAP);
impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { DeleteObject(self.0) };
        }
    }
}

struct SelectedObject {
    hdc: HDC,
    previous: HGDIOBJ,
}
impl Drop for SelectedObject {
    fn drop(&mut self) {
        unsafe { SelectObject(self.hdc, self.previous) };
    }
}

fn select_object(hdc: HDC, object: HGDIOBJ) -> Result<SelectedObject, String> {
    let previous = unsafe { SelectObject(hdc, object) };
    if previous.is_null() || previous as isize == -1 {
        return Err("SelectObject failed".to_owned());
    }
    Ok(SelectedObject { hdc, previous })
}

fn zero_bmi(width: i32, height: i32) -> BITMAPINFO {
    let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = width;
    bmi.bmiHeader.biHeight = -height;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;
    bmi
}

/// Top-left corner that places a `width` x `height` frame around the centre of
/// `rect` (the window before this presentation). Keeping the centre fixed is
/// what lets the ring stack grow or shrink the layered window symmetrically.
///
/// The invariant is the integer anchor `left + width / 2` (and `top + height / 2`):
/// the old anchor is kept even when the new width has the other parity. Using
/// the doubled centre instead made 600 -> 611 -> 600 drift from -6 to -1 and
/// shifted the clock on every thickness change.
fn centered_destination(rect: &RECT, width: i32, height: i32) -> (i32, i32) {
    let old_width = i64::from(rect.right) - i64::from(rect.left);
    let old_height = i64::from(rect.bottom) - i64::from(rect.top);
    let x = i64::from(rect.left) + old_width / 2 - i64::from(width) / 2;
    let y = i64::from(rect.top) + old_height / 2 - i64::from(height) / 2;
    (x as i32, y as i32)
}

/// Hand one premultiplied BGRA frame to the layered window through a top-down
/// 32-bpp DIB section. The DIB, its bitmap, memory DC and screen DC are all
/// released through Drop on every success and error path.
fn present_layered(hwnd: HWND, presentation: &Presentation) -> Result<(), String> {
    let width = i32::try_from(presentation.width).map_err(|_| "frame is too wide".to_owned())?;
    let height = i32::try_from(presentation.height).map_err(|_| "frame is too tall".to_owned())?;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "frame is too large".to_owned())?;
    if width <= 0 || height <= 0 || presentation.bgra.len() != expected {
        return Err("invalid BGRA frame for UpdateLayeredWindow".to_owned());
    }
    let mut window_rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(hwnd, &mut window_rect) } == 0 {
        return Err(format!(
            "GetWindowRect failed (GetLastError={})",
            unsafe { GetLastError() }
        ));
    }
    let (dest_x, dest_y) = centered_destination(&window_rect, width, height);

    unsafe {
        let screen = ScreenDc(GetDC(std::ptr::null_mut()));
        if screen.0.is_null() {
            return Err("GetDC(NULL) failed".to_owned());
        }
        let mem = MemoryDc(CreateCompatibleDC(screen.0));
        if mem.0.is_null() {
            return Err("CreateCompatibleDC failed".to_owned());
        }

        let bmi = zero_bmi(width, height);
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib = OwnedBitmap(CreateDIBSection(
            mem.0,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        ));
        if dib.0.is_null() || bits.is_null() {
            return Err("CreateDIBSection failed".to_owned());
        }
        let _selection = select_object(mem.0, dib.0)?;
        std::ptr::copy_nonoverlapping(presentation.bgra.as_ptr(), bits as *mut u8, presentation.bgra.len());

        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let size = SIZE { cx: width, cy: height };
        let source = POINT { x: 0, y: 0 };
        let destination = POINT { x: dest_x, y: dest_y };
        let ok = UpdateLayeredWindow(
            hwnd,
            screen.0,
            &destination,
            &size,
            mem.0,
            &source,
            0,
            &blend,
            ULW_ALPHA,
        );
        if ok == 0 {
            return Err(format!(
                "UpdateLayeredWindow failed (GetLastError={})",
                GetLastError()
            ));
        }
    }
    Ok(())
}

/// Split the WM_DWMSENDICONICTHUMBNAIL lParam: HIWORD is the maximum width,
/// LOWORD the maximum height. A thumbnail must not exceed either bound.
fn thumbnail_max_size(lparam: LPARAM) -> (u32, u32) {
    let packed = lparam as u32;
    ((packed >> 16) & 0xffff, packed & 0xffff)
}

/// Largest square that fits inside the DWM maximum width/height.
fn thumbnail_side(max_width: u32, max_height: u32) -> u32 {
    max_width.min(max_height)
}

/// Create a top-down 32-bpp DIB section holding premultiplied BGRA pixels.
/// Used for the DWM thumbnail and live-preview bitmaps.
fn bitmap_from_bgra(width: u32, height: u32, bgra: &[u8]) -> Option<OwnedBitmap> {
    let w = i32::try_from(width).ok()?;
    let h = i32::try_from(height).ok()?;
    if w <= 0 || h <= 0 {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if bgra.len() != expected {
        return None;
    }
    unsafe {
        let screen = ScreenDc(GetDC(std::ptr::null_mut()));
        if screen.0.is_null() {
            return None;
        }
        let bmi = zero_bmi(w, h);
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bitmap = OwnedBitmap(CreateDIBSection(
            screen.0,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        ));
        if bitmap.0.is_null() || bits.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
        Some(bitmap)
    }
}

/// Filtered area downscale of premultiplied BGRA. Every destination pixel is
/// the weighted average of its exact source rectangle, so the square dial stays
/// square and nothing is cropped or padded outside its bounds.
fn scale_bgra_box(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Option<Vec<u8>> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return None;
    }
    let expected_src = (src_w as usize)
        .checked_mul(src_h as usize)?
        .checked_mul(4)?;
    if src.len() != expected_src {
        return None;
    }
    let expected_dst = (dst_w as usize)
        .checked_mul(dst_h as usize)?
        .checked_mul(4)?;
    if src_w == dst_w && src_h == dst_h {
        // Same-size thumbnail: copy fallibly, never to_vec() on a huge frame.
        let mut copy = Vec::new();
        copy.try_reserve_exact(src.len()).ok()?;
        copy.extend_from_slice(src);
        return Some(copy);
    }

    // Reserve fallibly: a refused multi-hundred-megabyte thumbnail only
    // returns None and hides the optional preview, it must not abort the clock.
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(expected_dst).ok()?;
    out.resize(expected_dst, 0);
    let fx = f64::from(src_w) / f64::from(dst_w);
    let fy = f64::from(src_h) / f64::from(dst_h);
    let area = fx * fy;

    for dy in 0..dst_h {
        let y0 = f64::from(dy) * fy;
        let y1 = y0 + fy;
        let iy0 = y0.floor() as u32;
        let iy1 = (y1.ceil() as u32).min(src_h).max(iy0 + 1);
        for dx in 0..dst_w {
            let x0 = f64::from(dx) * fx;
            let x1 = x0 + fx;
            let ix0 = x0.floor() as u32;
            let ix1 = (x1.ceil() as u32).min(src_w).max(ix0 + 1);
            let mut sum = [0.0_f64; 4];
            for iy in iy0..iy1 {
                let oy = y1.min(f64::from(iy + 1)) - y0.max(f64::from(iy));
                if oy <= 0.0 {
                    continue;
                }
                for ix in ix0..ix1 {
                    let ox = x1.min(f64::from(ix + 1)) - x0.max(f64::from(ix));
                    if ox <= 0.0 {
                        continue;
                    }
                    let weight = ox * oy;
                    let si = ((iy * src_w + ix) as usize) * 4;
                    for channel in 0..4 {
                        sum[channel] += f64::from(src[si + channel]) * weight;
                    }
                }
            }
            let di = ((dy * dst_w + dx) as usize) * 4;
            for channel in 0..4 {
                out[di + channel] = (sum[channel] / area).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Some(out)
}

/// Clean downscaled square of the last full frame for WM_DWMSENDICONICTHUMBNAIL.
/// No overlay, text or centre patch: only the complete dial is reduced.
fn thumbnail_pixels(frame: &Presentation, side: u32) -> Option<Vec<u8>> {
    if side == 0 {
        return None;
    }
    scale_bgra_box(&frame.bgra, frame.width, frame.height, side, side)
}

/// Answer WM_DWMSENDICONICTHUMBNAIL from our own premultiplied BGRA frame.
/// On any missing/invalid data we simply do not call DWM, so it keeps its own
/// safe fallback instead of receiving a malformed bitmap.
fn on_dwm_thumbnail(hwnd: HWND, lparam: LPARAM) {
    let (max_width, max_height) = thumbnail_max_size(lparam);
    let requested = thumbnail_side(max_width, max_height);
    if requested == 0 {
        return;
    }
    let prepared = with_state_mut(|state| {
        if state.fatal || state.calendar_hidden {
            return None;
        }
        let frame = state.frame.as_ref()?;
        let side = requested.min(frame.width).min(frame.height);
        let pixels = thumbnail_pixels(frame, side)?;
        Some((side, pixels))
    })
    .flatten();
    let Some((side, pixels)) = prepared else {
        return;
    };
    if let Some(bitmap) = bitmap_from_bgra(side, side, &pixels) {
        let _ = unsafe { DwmSetIconicThumbnail(hwnd, bitmap.0, 0) };
        // DwmSetIconicThumbnail copies the image; OwnedBitmap deletes our DIB here.
    }
}

/// Answer WM_DWMSENDICONICLIVEPREVIEWBITMAP with the full current frame.
/// The bitmap never exceeds the client area and keeps the square aspect.
fn on_dwm_live_preview(hwnd: HWND) {
    let mut client: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut client) } == 0 {
        return;
    }
    let client_side = client.right.max(0).min(client.bottom.max(0)) as u32;
    let prepared = with_state_mut(|state| {
        if state.fatal || state.calendar_hidden {
            return None;
        }
        let frame = state.frame.as_ref()?;
        let side = if client_side == 0 {
            frame.width.min(frame.height)
        } else {
            frame.width.min(frame.height).min(client_side)
        };
        if side == 0 {
            return None;
        }
        let pixels = scale_bgra_box(&frame.bgra, frame.width, frame.height, side, side)?;
        Some((side, pixels))
    })
    .flatten();
    let Some((side, pixels)) = prepared else {
        return;
    };
    if let Some(bitmap) = bitmap_from_bgra(side, side, &pixels) {
        let _ = unsafe {
            DwmSetIconicLivePreviewBitmap(hwnd, bitmap.0, std::ptr::null(), 0)
        };
    }
}

/// Ask DWM for an iconic-tile (taskbar) and live-preview representation.
/// A failure is not fatal: Windows then falls back to its normal preview.
fn enable_iconic_representation(hwnd: HWND) {
    let enabled: i32 = 1;
    let value = &enabled as *const i32 as *const c_void;
    let size = size_of::<i32>() as u32;
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_FORCE_ICONIC_REPRESENTATION, value, size);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_HAS_ICONIC_BITMAP, value, size);
    }
}

// ── Taskbar hover preview ──────────────────────────────────────────────────

fn class_name_of(hwnd: HWND) -> Option<String> {
    let mut buffer = [0_u16; 128];
    let length = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    if length <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..length as usize]))
}

fn is_shell_tray_class(name: &str) -> bool {
    name == "Shell_TrayWnd" || name == "Shell_SecondaryTrayWnd"
}

/// Point lies in a monitor's non-work-area edge band (a top taskbar included).
fn point_in_taskbar_band(point: POINT, monitor: &RECT, work: &RECT) -> bool {
    let in_monitor = point.x >= monitor.left
        && point.x < monitor.right
        && point.y >= monitor.top
        && point.y < monitor.bottom;
    let in_work = point.x >= work.left
        && point.x < work.right
        && point.y >= work.top
        && point.y < work.bottom;
    in_monitor && !in_work
}

fn point_in_taskbar_band_at(point: POINT) -> bool {
    match monitor_rects_at(point) {
        Some((monitor, work)) => point_in_taskbar_band(point, &monitor, &work),
        None => false,
    }
}

/// The cursor must be over the taskbar itself (primary or secondary), not over
/// an arbitrary application window. WindowFromPoint is cheap and hook-free.
/// User32's tray class is accepted, and so is a non-work-area monitor band:
/// this also covers a non-standard top taskbar whose window class differs.
fn taskbar_root_at(point: POINT) -> Option<HWND> {
    let hit = unsafe { WindowFromPoint(point) };
    if hit.is_null() {
        if point_in_taskbar_band_at(point) {
            return Some(std::ptr::null_mut());
        }
        return None;
    }
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    let root = if root.is_null() { hit } else { root };
    let class_is_tray = class_name_of(root)
        .map(|name| is_shell_tray_class(&name))
        .unwrap_or(false);
    if class_is_tray || point_in_taskbar_band_at(point) {
        Some(root)
    } else {
        None
    }
}

fn name_identifies_w_clock(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("w-clock") || lower.contains("w clock") || lower.contains("wclock")
}

unsafe fn accessible_slot(accessible: *mut c_void, index: usize) -> *mut c_void {
    let table = *(accessible as *mut *mut *mut c_void);
    if table.is_null() {
        return std::ptr::null_mut();
    }
    *table.add(index)
}

/// IAccessible::get_accName is IUnknown(3) + IDispatch(4) + 3 methods = slot 10.
unsafe fn accessible_name(accessible: *mut c_void, child: Variant) -> Option<String> {
    let slot = accessible_slot(accessible, 10);
    if slot.is_null() {
        return None;
    }
    let get_name: unsafe extern "system" fn(*mut c_void, Variant, *mut *mut u16) -> i32 =
        std::mem::transmute(slot);
    let mut name: *mut u16 = std::ptr::null_mut();
    let result = get_name(accessible, child, &mut name);
    if result < 0 || name.is_null() {
        return None;
    }
    let length = SysStringLen(name) as usize;
    let text = if length == 0 {
        String::new()
    } else {
        let slice = std::slice::from_raw_parts(name, length);
        String::from_utf16_lossy(slice)
    };
    SysFreeString(name);
    Some(text)
}

unsafe fn release_accessible(accessible: *mut c_void) {
    let slot = accessible_slot(accessible, 2);
    if slot.is_null() {
        return;
    }
    let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(slot);
    let _ = release(accessible);
}

/// Result of the one-shot accessible-name probe under a stationary cursor.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HoverProbe {
    Match,
    Foreign,
    Unknown,
}

fn non_empty_name(text: &str) -> bool {
    !text.trim().is_empty()
}

/// Ask MSAA (through the Windows 11 UIA bridge) for the accessible name of the
/// object under the stationary cursor. We only compare names — no UI is invoked.
/// A non-empty foreign name is trusted: another taskbar button was hit.
fn probe_w_clock_taskbar_entry(point: POINT) -> HoverProbe {
    let mut accessible: *mut c_void = std::ptr::null_mut();
    let mut child = Variant {
        vt: 0,
        reserved: [0; 3],
        data: [0; 2],
    };
    let result = unsafe { AccessibleObjectFromPoint(point, &mut accessible, &mut child) };
    if result < 0 || accessible.is_null() {
        return HoverProbe::Unknown;
    }
    let direct = unsafe { accessible_name(accessible, child) };
    let direct_text = direct.as_deref();
    let mut exists_name = direct_text.map(non_empty_name).unwrap_or(false);
    let mut matched = direct_text.map(name_identifies_w_clock).unwrap_or(false);
    if !matched {
        let self_child = Variant {
            vt: 3, // VT_I4
            reserved: [0; 3],
            data: [0; 2], // CHILDID_SELF = 0
        };
        if let Some(text) = unsafe { accessible_name(accessible, self_child) } {
            if non_empty_name(&text) {
                exists_name = true;
                if name_identifies_w_clock(&text) {
                    matched = true;
                }
            }
        }
    };
    unsafe { release_accessible(accessible) };
    if matched {
        HoverProbe::Match
    } else if exists_name {
        HoverProbe::Foreign
    } else {
        HoverProbe::Unknown
    }
}

fn taskbar_dpi(root: HWND) -> u32 {
    let dpi = if root.is_null() {
        0
    } else {
        unsafe { GetDpiForWindow(root) }
    };
    if dpi != 0 {
        return dpi;
    }
    let system = unsafe { GetDpiForSystem() };
    if system != 0 {
        system
    } else {
        96
    }
}

fn monitor_rects_at(point: POINT) -> Option<(RECT, RECT)> {
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return None;
    }
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }
    Some((info.rcMonitor, info.rcWork))
}

/// Place the preview at the taskbar button's position along the edge, past a
/// reserve for the standard taskbar flyout (175 logical px at 100% DPI). For a
/// top taskbar the preview goes directly below that flyout. All four edges work.
fn hover_preview_rect(cursor: POINT, monitor: &RECT, work: &RECT, side: i32) -> RECT {
    let side = side.max(1);
    let gap = (side * 3 / 100).max(4);
    let reserve = side * 175 / 400;
    let taskbar_top = work.top > monitor.top;
    let taskbar_bottom = work.bottom < monitor.bottom;
    let taskbar_left = work.left > monitor.left;
    let taskbar_right = work.right < monitor.right;
    let horizontal_edge = taskbar_top || taskbar_bottom || (!taskbar_left && !taskbar_right);

    let max_left = (work.right - side).max(work.left);
    let max_top = (work.bottom - side).max(work.top);
    let mut left;
    let mut top;
    if horizontal_edge {
        left = (cursor.x - side / 2).clamp(work.left, max_left);
        top = if taskbar_top {
            work.top + reserve
        } else {
            work.bottom - reserve - side
        };
    } else {
        top = (cursor.y - side / 2).clamp(work.top, max_top);
        left = if taskbar_left {
            work.left + reserve
        } else {
            work.right - reserve - side
        };
    }
    left = left.clamp(work.left, max_left);
    top = top.clamp(work.top, max_top);
    let mut rect = RECT {
        left,
        top,
        right: left + side,
        bottom: top + side,
    };

    // Auto-hidden taskbars may leave work area equal to the monitor. Never put
    // the preview under the cursor: WindowFromPoint must keep seeing the tray.
    if cursor.x >= rect.left
        && cursor.x < rect.right
        && cursor.y >= rect.top
        && cursor.y < rect.bottom
    {
        if horizontal_edge {
            let moved = if cursor.y >= rect.top + side / 2 {
                cursor.y - side - gap
            } else {
                cursor.y + gap
            };
            rect.top = moved.clamp(work.top, (work.bottom - side).max(work.top));
            rect.bottom = rect.top + side;
        } else {
            let moved = if cursor.x >= rect.left + side / 2 {
                cursor.x - side - gap
            } else {
                cursor.x + gap
            };
            rect.left = moved.clamp(work.left, (work.right - side).max(work.left));
            rect.right = rect.left + side;
        }
    }
    rect
}

fn create_hover_window(hinstance: HINSTANCE) -> Result<HWND, String> {
    let class_name = wide("WClockHoverPreview");
    let title = wide("W-Clock hover preview");
    let window_class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(hover_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };
    let atom = unsafe { RegisterClassExW(&window_class) };
    if atom == 0 {
        let error = unsafe { GetLastError() };
        if error != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!("RegisterClassExW(hover) failed (GetLastError={error})"));
        }
    }
    let hover = unsafe {
        CreateWindowExW(
            HOVER_WINDOW_EX_STYLE,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            HOVER_LOGICAL_SIDE as i32,
            HOVER_LOGICAL_SIDE as i32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        )
    };
    if hover.is_null() {
        Err(format!(
            "CreateWindowExW(hover) failed (GetLastError={})",
            unsafe { GetLastError() }
        ))
    } else {
        Ok(hover)
    }
}

unsafe extern "system" fn hover_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            on_paint(hwnd);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn hide_hover_preview() {
    let hover = with_state_mut(|state| {
        if state.hover_visible {
            state.hover_visible = false;
            state.hover_hwnd
        } else {
            std::ptr::null_mut()
        }
    })
    .unwrap_or(std::ptr::null_mut());
    if !hover.is_null() {
        unsafe { ShowWindow(hover, SW_HIDE) };
    }
}

// ── T-010: native Windows calendar-band tooltip ──────────────────────────
//
// This is a real TOOLTIPS_CLASSW window, deliberately separate from the
// taskbar hover preview. It is shown only from main's single PublishedView:
// the measured Paper layout and the calendar projection/index of exactly the
// frame on screen. The text model (pure) lives in calendar_sync::tooltip.

thread_local! {
    /// The tooltip control's previous window proc for the single tooltip
    /// window owned by this thread. Used only to forward non-wheel messages.
    static CALENDAR_TOOLTIP_OLD_PROC: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// Description of the single tracked tooltip tool (the whole main window is
/// not its hit rect; TTF_TRACK positions the tooltip explicitly at the cursor).
fn calendar_tooltip_info(main: HWND, text: *mut u16) -> TTTOOLINFOW {
    TTTOOLINFOW {
        // NOT size_of::<TTTOOLINFOW>() (72 on x64): that includes the trailing
        // lpReserved pointer and TTM_ADDTOOLW returns 0 for it. ComCtl32 wants
        // the V2-sized structure (TTTOOLINFOW_V2_SIZE, 64 on x64) for add /
        // update / track-activate / deactivate alike.
        cbSize: TTTOOLINFOW_V2_SIZE as u32,
        uFlags: TTF_TRACK | TTF_ABSOLUTE,
        hwnd: main,
        uId: CALENDAR_TOOLTIP_TOOL_ID,
        rect: RECT { left: 0, top: 0, right: 0, bottom: 0 },
        hinst: unsafe { GetModuleHandleW(std::ptr::null()) },
        lpszText: text,
        lParam: 0,
        lpReserved: std::ptr::null_mut(),
    }
}

/// Create the (single) native tooltip window and add the single tracked tool.
/// No meeting data is logged if this fails; the caller only hides the
/// tooltip and keeps the clock's ordinary frame unaffected.
fn calendar_tooltip_create(main: HWND) -> Result<HWND, String> {
    // Register the common-control window classes (including tooltips_class32)
    // explicitly, before CreateWindowExW. Calling InitCommonControlsEx also
    // gives the release binary a real comctl32 import; the class registration
    // is not left to an implicit module/class side effect. A refusal is shown
    // as a hidden tooltip, never as an old stale one.
    let common_controls = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_WIN95_CLASSES,
    };
    if unsafe { InitCommonControlsEx(&common_controls) } == 0 {
        return Err(format!(
            "InitCommonControlsEx(tooltips_class32) failed (GetLastError={})",
            unsafe { GetLastError() }
        ));
    }
    let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
    if hinstance.is_null() {
        return Err("GetModuleHandleW failed for the calendar tooltip".to_owned());
    }
    let style = WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX | TTS_NOANIMATE;
    let ex_style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let tip = unsafe {
        CreateWindowExW(
            ex_style,
            TOOLTIPS_CLASSW,
            std::ptr::null(),
            style,
            0,
            0,
            0,
            0,
            main,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        )
    };
    if tip.is_null() {
        return Err(format!(
            "CreateWindowExW(calendar tooltip) failed (GetLastError={})",
            unsafe { GetLastError() }
        ));
    }
    // Wrap long titles instead of putting one huge line on screen. The value
    // is in physical pixels at the window's DPI (no guessed 96).
    let dpi = unsafe { GetDpiForWindow(main) }.max(96);
    let max_width = i64::from(460u32) * i64::from(dpi) / 96;
    let max_width = i32::try_from(max_width).unwrap_or(640).max(120);
    unsafe { SendMessageW(tip, TTM_SETMAXTIPWIDTH, 0, max_width as LPARAM) };
    let mut empty = [0u16; 1];
    let mut info = calendar_tooltip_info(main, empty.as_mut_ptr());
    let added = unsafe {
        SendMessageW(tip, TTM_ADDTOOLW, 0, &mut info as *mut TTTOOLINFOW as LPARAM)
    };
    if added == 0 {
        unsafe { DestroyWindow(tip) };
        return Err("TTM_ADDTOOLW failed for the calendar tooltip".to_owned());
    }
    // The native control may receive the wheel itself when the pointer is
    // over the list. Subclass only to post that wheel as a scalar message to
    // the clock: the list scrolls and the clock diameter is never touched.
    let old_proc = unsafe { GetWindowLongPtrW(tip, GWLP_WNDPROC) };
    if old_proc != 0 && old_proc != -1 {
        CALENDAR_TOOLTIP_OLD_PROC.with(|cell| cell.set(old_proc));
        let previous = unsafe {
            SetWindowLongPtrW(
                tip,
                GWLP_WNDPROC,
                calendar_tooltip_subclass_proc as *const () as usize as isize,
            )
        };
        if previous == 0 {
            unsafe { DestroyWindow(tip) };
            return Err("SetWindowLongPtrW(calendar tooltip) failed".to_owned());
        }
    }
    Ok(tip)
}

/// Subclass proc of the native tooltip: forward all messages to the control's
/// own proc, except WM_MOUSEWHEEL. That wheel is posted to the clock window as
/// a scalar so the list scrolls without reaching the clock's zoom path.
unsafe extern "system" fn calendar_tooltip_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEWHEEL {
        let delta = ((wparam >> 16) & 0xffff) as u16 as i16 as i32;
        let main = unsafe { GetWindow(hwnd, GW_OWNER) };
        if !main.is_null() {
            unsafe {
                PostMessageW(
                    main,
                    WM_CALENDAR_TOOLTIP_WHEEL,
                    delta as isize as WPARAM,
                    0,
                )
            };
        }
        return 0;
    }
    let old_proc = CALENDAR_TOOLTIP_OLD_PROC.with(|cell| cell.get());
    if old_proc == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let previous: WNDPROC = std::mem::transmute(old_proc);
    unsafe { CallWindowProcW(previous, hwnd, msg, wparam, lparam) }
}

/// Deactivate the tracked tooltip and forget everything read from the frame.
/// The window itself is kept for the next hover; on_destroy destroys it.
fn hide_calendar_tooltip(hwnd: HWND) {
    let (tip, visible, timer_running) = with_state_mut(|state| {
        let tip = state.calendar_tooltip_hwnd;
        let visible = state.calendar_tooltip_visible;
        let timer_running = state.calendar_tooltip_timer;
        state.calendar_tooltip_visible = false;
        state.calendar_tooltip_content = None;
        state.calendar_tooltip_anchor = None;
        state.calendar_tooltip_second = None;
        state.calendar_tooltip_scroll = 0;
        state.calendar_tooltip_position = None;
        state.calendar_tooltip_timer = false;
        state.calendar_tooltip_pinned = false;
        (tip, visible, timer_running)
    })
    .unwrap_or((std::ptr::null_mut(), false, false));
    if timer_running {
        unsafe { KillTimer(hwnd, TIMER_CALENDAR_TOOLTIP) };
    }
    if !tip.is_null() && visible {
        let mut info = calendar_tooltip_info(hwnd, std::ptr::null_mut());
        unsafe { SendMessageW(tip, TTM_TRACKACTIVATE, 0, &mut info as *mut TTTOOLINFOW as LPARAM) };
    }
}

/// Destroy the tooltip window on window close/destruction. All data handles are
/// dropped with the state; no meeting data reaches any log.
fn destroy_calendar_tooltip() {
    let (tip, timer_running) = WINDOW_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return (std::ptr::null_mut(), false);
        };
        let Some(state) = guard.as_mut() else {
            return (std::ptr::null_mut(), false);
        };
        let tip = state.calendar_tooltip_hwnd;
        let timer_running = state.calendar_tooltip_timer;
        state.calendar_tooltip_hwnd = std::ptr::null_mut();
        state.calendar_tooltip_visible = false;
        state.calendar_tooltip_content = None;
        state.calendar_tooltip_anchor = None;
        state.calendar_tooltip_second = None;
        state.calendar_tooltip_scroll = 0;
        state.calendar_tooltip_position = None;
        state.calendar_tooltip_timer = false;
        state.calendar_tooltip_pinned = false;
        (tip, timer_running)
    });
    let _ = timer_running;
    if !tip.is_null() {
        unsafe { DestroyWindow(tip) };
    }
}

fn cursor_screen_point() -> Option<POINT> {
    let mut point = POINT { x: 0, y: 0 };
    (unsafe { GetCursorPos(&mut point) } != 0).then_some(point)
}

/// True only when `point` (screen coordinates) lies inside our visible native
/// tooltip window. Used to keep the tooltip while the pointer is over the list
/// (the clock sees no mouse move there in the ordinary topmost-tooltip case).
fn calendar_tooltip_point_inside(point: POINT) -> bool {
    let tip = with_state_mut(|state| {
        if state.calendar_tooltip_visible {
            state.calendar_tooltip_hwnd
        } else {
            std::ptr::null_mut()
        }
    })
    .unwrap_or(std::ptr::null_mut());
    if tip.is_null() || unsafe { IsWindowVisible(tip) } == 0 {
        return false;
    }
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(tip, &mut rect) } == 0 {
        return false;
    }
    point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
}

/// Show/update the native tooltip text and position. `place_at` is Some only
/// when the pointer is over a calendar band (fresh hover); None keeps the
/// existing anchor while the pointer is over the list or a frame changed.
fn calendar_tooltip_show_text(
    main: HWND,
    text: &str,
    place_at: Option<POINT>,
) -> Result<POINT, String> {
    let mut tip = with_state_mut(|state| state.calendar_tooltip_hwnd)
        .unwrap_or(std::ptr::null_mut());
    if !tip.is_null() && unsafe { IsWindow(tip) } == 0 {
        with_state_mut(|state| state.calendar_tooltip_hwnd = std::ptr::null_mut());
        tip = std::ptr::null_mut();
    }
    if tip.is_null() {
        tip = calendar_tooltip_create(main)?;
        with_state_mut(|state| state.calendar_tooltip_hwnd = tip);
    }
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let mut info = calendar_tooltip_info(main, wide.as_mut_ptr());
    unsafe {
        SendMessageW(
            tip,
            TTM_UPDATETIPTEXTW,
            0,
            &mut info as *mut TTTOOLINFOW as LPARAM,
        )
    };
    let previous_position = with_state_mut(|state| state.calendar_tooltip_position)
        .flatten();
    let mut desired = match place_at.or(previous_position) {
        Some(position) => position,
        None => {
            let cursor = cursor_screen_point().ok_or_else(|| "GetCursorPos failed".to_owned())?;
            calendar_tooltip_position_near(main, cursor)
        }
    };
    let packed = ((desired.x as u16 as usize) | ((desired.y as u16 as usize) << 16)) as LPARAM;
    unsafe { SendMessageW(tip, TTM_TRACKPOSITION, 0, packed) };
    let active = unsafe {
        SendMessageW(
            tip,
            TTM_TRACKACTIVATE,
            1,
            &mut info as *mut TTTOOLINFOW as LPARAM,
        )
    };
    if unsafe { IsWindowVisible(tip) } == 0 {
        let _ = active;
        return Err("TTM_TRACKACTIVATE failed for the calendar tooltip".to_owned());
    }
    // Keep the whole tooltip inside the nearest monitor's work area. Shift
    // from the real window rect rather than guessing the tooltip's size.
    if let Some((_, work)) = monitor_rects_at(desired) {
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetWindowRect(tip, &mut rect) } != 0 {
            let mut dx = 0i32;
            let mut dy = 0i32;
            if rect.right > work.right {
                dx = work.right - rect.right;
            }
            if rect.left + dx < work.left {
                dx += work.left - (rect.left + dx);
            }
            if rect.bottom > work.bottom {
                dy = work.bottom - rect.bottom;
            }
            if rect.top + dy < work.top {
                dy += work.top - (rect.top + dy);
            }
            if dx != 0 || dy != 0 {
                desired.x = desired.x.saturating_add(dx);
                desired.y = desired.y.saturating_add(dy);
                let packed =
                    ((desired.x as u16 as usize) | ((desired.y as u16 as usize) << 16)) as LPARAM;
                unsafe { SendMessageW(tip, TTM_TRACKPOSITION, 0, packed) };
            }
        }
    }
    Ok(desired)
}

/// 16 logical pixels to the right and below the pointer, scaled for the DPI
/// of the window that owns the tooltip; never derived from the screen's
/// primary DPI.
fn calendar_tooltip_position_near(main: HWND, cursor: POINT) -> POINT {
    let dpi = unsafe { GetDpiForWindow(main) }.max(96);
    let offset_x = i64::from(16u32) * i64::from(dpi) / 96;
    let offset_y = i64::from(20u32) * i64::from(dpi) / 96;
    POINT {
        x: cursor.x.saturating_add(i32::try_from(offset_x).unwrap_or(16)),
        y: cursor.y.saturating_add(i32::try_from(offset_y).unwrap_or(20)),
    }
}

fn calendar_tooltip_ensure_timer(hwnd: HWND) {
    let need_timer = with_state_mut(|state| {
        if state.calendar_tooltip_timer {
            false
        } else {
            state.calendar_tooltip_timer = true;
            true
        }
    })
    .unwrap_or(false);
    if need_timer && unsafe { SetTimer(hwnd, TIMER_CALENDAR_TOOLTIP, CALENDAR_TOOLTIP_POLL_MS, None) } == 0 {
        with_state_mut(|state| state.calendar_tooltip_timer = false);
    }
}

/// Install a freshly built tooltip after `calendar_tooltip_show_text` succeeded.
fn calendar_tooltip_installed(
    hwnd: HWND,
    content: CalendarTooltip,
    anchor: CalendarLayerId,
    dial_second: u32,
    scroll: usize,
    position: POINT,
) {
    with_state_mut(|state| {
        state.calendar_tooltip_content = Some(content);
        state.calendar_tooltip_anchor = Some(anchor);
        state.calendar_tooltip_second = Some(dial_second);
        state.calendar_tooltip_scroll = scroll;
        state.calendar_tooltip_position = Some(position);
        state.calendar_tooltip_visible = true;
    });
    calendar_tooltip_ensure_timer(hwnd);
}


/// Current countdown time for the displayed frame. A fresh source sample is
/// used only while it still belongs to the frame's verified local week and
/// UTC offset; otherwise the frame's own stored second is kept, so a stale
/// frame can never be reinterpreted with another week/zone. This uses the
/// existing TimeSource (including its test/debug clock) and never renders or
/// re-projects the frame.
fn tooltip_now_for_frame(
    state: &ShellState,
    frame: &PublishedView,
    projection: &CalendarProjection,
) -> TooltipNow {
    debug_assert_eq!(frame.utc_minute, frame.utc_second.div_euclid(60));
    let fallback = TooltipNow {
        utc_second: frame.utc_second,
        local_second: frame.local_second,
    };
    let sample = state.source.sample();
    if sample.offset_minutes != frame.offset_minutes {
        return fallback;
    }
    let Some(sample_date) = chrono::NaiveDate::from_ymd_opt(
        sample.local.year,
        u32::from(sample.local.month),
        u32::from(sample.local.day),
    ) else {
        return fallback;
    };
    let days = (sample_date - projection.week_monday).num_days();
    if !(0..7).contains(&days) {
        return fallback;
    }
    let Ok(snapshot) = WeekSnapshot::from_local_time(sample.local, false) else {
        return fallback;
    };
    let local_second = u32::from(snapshot.minute_of_week) * 60
        + u32::from(sample.local.second.min(59));
    TooltipNow {
        utc_second: sample
            .utc_minute
            .saturating_mul(60)
            .saturating_add(i64::from(sample.local.second.min(59))),
        local_second,
    }
}

/// Pure routing of one tooltip refresh. A pinned card is never replaced or
/// hidden by the pointer path: only an explicit forced refresh (new frame,
/// timer tick) rebuilds it from its own anchored identity. Everything else is
/// the old hover evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TooltipRefreshPlan {
    Hide,
    FromAnchor,
    Hover,
    Nothing,
}

fn tooltip_refresh_plan(
    ready: bool,
    pinned: bool,
    visible: bool,
    force_rebuild: bool,
    over_tooltip: bool,
) -> TooltipRefreshPlan {
    if !ready {
        return TooltipRefreshPlan::Hide;
    }
    if pinned {
        return if force_rebuild {
            TooltipRefreshPlan::FromAnchor
        } else {
            TooltipRefreshPlan::Nothing
        };
    }
    if visible && over_tooltip {
        return if force_rebuild {
            TooltipRefreshPlan::FromAnchor
        } else {
            TooltipRefreshPlan::Nothing
        };
    }
    TooltipRefreshPlan::Hover
}

/// WM_MOUSELEAVE: a pinned card stays; the ordinary hover hides only after
/// the pointer has left both the clock and its visible list.
fn tooltip_mouseleave_hides(pinned: bool, inside_tooltip: bool) -> bool {
    !pinned && !inside_tooltip
}

/// The pinned/anchored rebuild input: the CURRENT frame's layer found by its
/// stable identity (never the old absolute layer index) and the same dial
/// second. None when the layer/band or its active match vanished.
fn tooltip_from_anchor_build(
    state: &ShellState,
) -> Option<(CalendarTooltip, CalendarLayerId, u32)> {
    let frame = state.frame.as_ref()?;
    let projection = frame.calendar.as_deref()?;
    let anchor = state.calendar_tooltip_anchor.clone()?;
    let dial_second = state.calendar_tooltip_second?;
    let layer = projection.layers.iter().find(|layer| layer.id == anchor)?;
    if frame.layout.band_for_layer(layer.layer_index).is_none() {
        return None;
    }
    let now = tooltip_now_for_frame(state, frame, projection);
    let content = tooltip::build_tooltip_for_layer_id(projection, &anchor, dial_second, now)?;
    Some((content, anchor, dial_second))
}

/// Content of the tooltip built for one physical client point from the
/// CURRENT displayed frame only (its layout, projection, verified week and
/// dial second). None: gap, local ring, hidden/revoked layer or no match.
struct TooltipAtPoint {
    content: CalendarTooltip,
    anchor: CalendarLayerId,
    dial_second: u32,
    same_anchor: bool,
    scroll: usize,
}

fn tooltip_at_point_build(state: &ShellState, x: f32, y: f32) -> Option<TooltipAtPoint> {
    let frame = state.frame.as_ref()?;
    let projection = frame.calendar.as_deref()?;
    if frame.presentation.width == 0 || frame.presentation.height != frame.presentation.width {
        return None;
    }
    let target = tooltip::target_at_physical(
        &frame.layout,
        frame.presentation.width,
        projection,
        x,
        y,
    )?;
    let layer = projection.layer(target.layer_index)?;
    let now = tooltip_now_for_frame(state, frame, projection);
    let content = tooltip::build_tooltip(projection, target.layer_index, target.dial_second, now)?;
    let same_anchor = state.calendar_tooltip_visible
        && state.calendar_tooltip_anchor.as_ref() == Some(&layer.id)
        && state.calendar_tooltip_second == Some(target.dial_second);
    let scroll = if same_anchor {
        state.calendar_tooltip_scroll
    } else {
        0
    };
    Some(TooltipAtPoint {
        content,
        anchor: layer.id.clone(),
        dial_second: target.dial_second,
        same_anchor,
        scroll,
    })
}

/// Frame changed while the pointer is over our list (or a frame refresh asked
/// us to rebuild the anchored target): re-resolve the same collection by
/// identity, never by the possibly shifted absolute layer index. A 401, 403,
/// disconnection, hidden appearance or a new week without the layer removes the
/// content and hides the tooltip without waiting for pointer movement.
fn refresh_calendar_tooltip_from_anchor(hwnd: HWND) {
    let built = with_state_mut(|state| tooltip_from_anchor_build(state)).flatten();
    let Some((content, anchor, dial_second)) = built else {
        hide_calendar_tooltip(hwnd);
        return;
    };
    let previous_scroll = with_state_mut(|state| state.calendar_tooltip_scroll).unwrap_or(0);
    let scroll = content.clamp_scroll(previous_scroll);
    let text = content.text(scroll);
    match calendar_tooltip_show_text(hwnd, &text, None) {
        Ok(position) => calendar_tooltip_installed(
            hwnd,
            content,
            anchor,
            dial_second,
            scroll,
            position,
        ),
        Err(_) => hide_calendar_tooltip(hwnd),
    }
}

/// Re-read pointer and the displayed frame: show/update a calendar band tooltip
/// or hide it. `force_rebuild` is true after one PublishedView replacement and
/// on the 120 ms visible-tooltip timer: an unchanged pointer still rebuilds
/// its countdown from a fresh same-zone/week second sample (never a frame
/// re-projection) or hides. False is the WM_MOUSEMOVE path and leaves a
/// stable anchor alone.
fn refresh_calendar_tooltip(hwnd: HWND, force_rebuild: bool) {
    let ready = with_state_mut(|state| {
        !state.fatal && !state.minimized && !state.calendar_hidden && state.frame.is_some()
    })
    .unwrap_or(false)
        && unsafe { IsWindowVisible(hwnd) } != 0;
    if !ready {
        hide_calendar_tooltip(hwnd);
        return;
    }
    let Some(cursor) = cursor_screen_point() else {
        hide_calendar_tooltip(hwnd);
        return;
    };
    let (visible, pinned) = with_state_mut(|state| {
        (state.calendar_tooltip_visible, state.calendar_tooltip_pinned)
    })
    .unwrap_or((false, false));
    let over_tooltip = visible && calendar_tooltip_point_inside(cursor);
    match tooltip_refresh_plan(ready, pinned, visible, force_rebuild, over_tooltip) {
        TooltipRefreshPlan::Hide => {
            hide_calendar_tooltip(hwnd);
            return;
        }
        TooltipRefreshPlan::FromAnchor => {
            refresh_calendar_tooltip_from_anchor(hwnd);
            return;
        }
        TooltipRefreshPlan::Nothing => return,
        TooltipRefreshPlan::Hover => {}
    }
    // A frame refresh can be forced while the mouse is still and another
    // window covers the clock: only the actually exposed clock may receive a
    // tooltip. (A real WM_MOUSEMOVE already proved this; this check is for
    // the no-movement update path.) The tooltip-window case returned above.
    let hit = unsafe { WindowFromPoint(cursor) };
    let hit_root = if hit.is_null() {
        std::ptr::null_mut()
    } else {
        unsafe { GetAncestor(hit, GA_ROOT) }
    };
    if hit_root != hwnd {
        hide_calendar_tooltip(hwnd);
        return;
    }
    let mut client = cursor;
    unsafe { ScreenToClient(hwnd, &mut client) };
    let mut client_rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut client_rect) } == 0 {
        hide_calendar_tooltip(hwnd);
        return;
    }
    if client.x < client_rect.left
        || client.x >= client_rect.right
        || client.y < client_rect.top
        || client.y >= client_rect.bottom
    {
        hide_calendar_tooltip(hwnd);
        return;
    }
    let built = with_state_mut(|state| {
        tooltip_at_point_build(state, client.x as f32, client.y as f32)
    })
    .flatten()
    .map(|point| {
        (
            point.content,
            point.anchor,
            point.dial_second,
            point.same_anchor,
            point.scroll,
        )
    });
    let Some((content, anchor, dial_second, same_anchor, previous_scroll)) = built else {
        hide_calendar_tooltip(hwnd);
        return;
    };
    if same_anchor && !force_rebuild {
        return;
    }
    let scroll = content.clamp_scroll(previous_scroll);
    let text = content.text(scroll);
    let place_at = if same_anchor {
        None
    } else {
        Some(calendar_tooltip_position_near(hwnd, cursor))
    };
    match calendar_tooltip_show_text(hwnd, &text, place_at) {
        Ok(position) => calendar_tooltip_installed(
            hwnd,
            content,
            anchor,
            dial_second,
            scroll,
            position,
        ),
        Err(_) => hide_calendar_tooltip(hwnd),
    }
}

/// Left click: show and pin the EXISTING calendar tooltip for an active
/// calendar segment at the clicked physical client point (WM_LBUTTONDOWN
/// lparam). Content comes only from the currently displayed PublishedView
/// (layout, projection, verified week, dial second, same-frame now) — never a
/// new request or another frame. True: a target existed and the single
/// tooltip now shows it pinned. False: gap, local ring, hidden/revoked layer,
/// no match or a show error — the caller keeps the old hide + drag path.
fn pin_calendar_tooltip_at(hwnd: HWND, client_x: i32, client_y: i32) -> bool {
    let built = with_state_mut(|state| {
        tooltip_at_point_build(state, client_x as f32, client_y as f32)
    })
    .flatten();
    let Some(built) = built else {
        return false;
    };
    let scroll = built.content.clamp_scroll(built.scroll);
    let text = built.content.text(scroll);
    let place_at = if built.same_anchor {
        None
    } else {
        let mut point = POINT {
            x: client_x,
            y: client_y,
        };
        if unsafe { ClientToScreen(hwnd, &mut point) } == 0 {
            return false;
        }
        Some(calendar_tooltip_position_near(hwnd, point))
    };
    match calendar_tooltip_show_text(hwnd, &text, place_at) {
        Ok(position) => {
            calendar_tooltip_installed(
                hwnd,
                built.content,
                built.anchor,
                built.dial_second,
                scroll,
                position,
            );
            with_state_mut(|state| state.calendar_tooltip_pinned = true);
            true
        }
        Err(_) => {
            hide_calendar_tooltip(hwnd);
            false
        }
    }
}

/// Mouse-wheel over the visible tooltip list: scroll it, never zoom the clock.
/// A non-scrolling (single-page) list still consumes the wheel so the clock
/// diameter stays fixed while the pointer is over the list.
fn calendar_tooltip_wheel(hwnd: HWND, delta: i32) {
    let updated = with_state_mut(|state| -> Option<String> {
        if !state.calendar_tooltip_visible {
            return None;
        }
        let content = state.calendar_tooltip_content.as_ref()?;
        let next = content.scroll_offset(state.calendar_tooltip_scroll, delta);
        if next == state.calendar_tooltip_scroll {
            return None;
        }
        state.calendar_tooltip_scroll = next;
        Some(content.text(next))
    })
    .flatten();
    let Some(text) = updated else {
        return;
    };
    match calendar_tooltip_show_text(hwnd, &text, None) {
        Ok(position) => {
            with_state_mut(|state| state.calendar_tooltip_position = Some(position));
        }
        Err(_) => hide_calendar_tooltip(hwnd),
    }
}


/// True when this wheel event must be consumed by the tooltip list instead of
/// the clock zoom. Two positions scroll the list: directly over the visible
/// tooltip window (always, so its list keeps working), and — crucially — at
/// the original calendar band under the pointer when a next/previous page
/// exists in the requested direction. That lets the user reach matches 7+
/// without crossing the 16/20-DIP gap or the 1–16-px band boundary. Everywhere
/// else `wheel_route` returns Zoom, preserving the ordinary clock wheel.
fn calendar_tooltip_wheel_should_scroll(hwnd: HWND, delta: i32) -> bool {
    if delta == 0 {
        return false;
    }
    let Some(cursor) = cursor_screen_point() else {
        return false;
    };
    let over_list = calendar_tooltip_point_inside(cursor);
    // Only an actually exposed clock may treat the cursor as being on its
    // anchor band (when main has focus the wheel can arrive while the pointer
    // is over another window).
    let hit = unsafe { WindowFromPoint(cursor) };
    let exposed_root = if hit.is_null() {
        std::ptr::null_mut()
    } else {
        unsafe { GetAncestor(hit, GA_ROOT) }
    };
    let exposed_clock = exposed_root == hwnd;
    let mut client = cursor;
    unsafe { ScreenToClient(hwnd, &mut client) };
    with_state_mut(|state| -> bool {
        if !state.calendar_tooltip_visible {
            return false;
        }
        let Some(content) = state.calendar_tooltip_content.as_ref() else {
            return false;
        };
        let mut on_anchor = false;
        if exposed_clock {
            if let Some(frame) = state.frame.as_ref() {
                if let Some(projection) = frame.calendar.as_deref() {
                    if let (Some(anchor), Some(second)) = (
                        state.calendar_tooltip_anchor.as_ref(),
                        state.calendar_tooltip_second,
                    ) {
                        if let Some(target) = tooltip::target_at_physical(
                            &frame.layout,
                            frame.presentation.width,
                            projection,
                            client.x as f32,
                            client.y as f32,
                        ) {
                            if let Some(layer) = projection.layer(target.layer_index) {
                                on_anchor =
                                    &layer.id == anchor && target.dial_second == second;
                            }
                        }
                    }
                }
            }
        }
        tooltip::wheel_route(
            delta,
            over_list,
            on_anchor,
            state.calendar_tooltip_scroll,
            content.matches.len(),
        ) == tooltip::TooltipWheelRoute::Scroll
    })
    .unwrap_or(false)
}


/// The poll timer only covers the case where the pointer is over the native
/// tooltip window (then the clock gets no WM_MOUSEMOVE). It hides/updates as
/// soon as the pointer leaves the list or its band loses the calendar layer.
fn calendar_tooltip_poll(hwnd: HWND) {
    if with_state_mut(|state| state.calendar_tooltip_visible).unwrap_or(false) {
        // The same stable anchor is rebuilt so a countdown that crosses an
        // event start/end within the current minute sees real seconds. Only
        // the small tooltip model is recomputed; the frame is not projected
        // or rendered again.
        refresh_calendar_tooltip(hwnd, true);
    }
}


/// Largest side of the square hover preview that still fits inside the work
/// area. A ring-expanded 1065 px frame over a 1920x1040 work area could not be
/// placed without covering the taskbar cursor, so the finished buffer is
/// shrunk instead of growing the preview beyond the work area.
fn hover_fit_side(side: i32, work: &RECT) -> i32 {
    let work_w = i64::from(work.right) - i64::from(work.left);
    let work_h = i64::from(work.bottom) - i64::from(work.top);
    let max_side = work_w.min(work_h).clamp(1, i64::from(i32::MAX));
    i32::try_from(i64::from(side.max(1)).min(max_side)).unwrap_or(1)
}

/// Shrink the already rendered hover frame to the work-area fit by box
/// filtering; None when the allocation is refused (the optional preview then
/// stays hidden). The main window's frame is not involved.
fn hover_fit_presentation(mut presentation: Presentation, work: &RECT) -> Option<Presentation> {
    let full_side = i32::try_from(presentation.width).ok()?;
    let side = hover_fit_side(full_side, work);
    if side == full_side {
        return Some(presentation);
    }
    let side = u32::try_from(side).ok()?;
    let bgra = scale_bgra_box(
        &presentation.bgra,
        presentation.width,
        presentation.height,
        side,
        side,
    )?;
    presentation.width = side;
    presentation.height = side;
    presentation.bgra = bgra;
    Some(presentation)
}

/// Show the separate live dial at a 400-logical-px base diameter plus the
/// active ring overlay (its actual frame decides the preview square, shrunk
/// to the work area when needed). Returns false (and stays hidden) on any
/// allocation/render error; the main clock is never affected.
fn show_hover_preview(point: POINT, root: HWND) -> bool {
    let Some((monitor, work)) = monitor_rects_at(point) else {
        return false;
    };
    let dpi = taskbar_dpi(root);
    let prepared = with_state_mut(|state| state.preview_presentation(dpi, HOVER_LOGICAL_SIDE));
    let presentation = match prepared {
        Some(Ok(presentation)) => presentation,
        _ => return false,
    };
    let Some(presentation) = hover_fit_presentation(presentation, &work) else {
        return false;
    };
    let Ok(side) = i32::try_from(presentation.width) else {
        return false;
    };
    if side <= 0 {
        return false;
    }
    let rect = hover_preview_rect(point, &monitor, &work, side);
    let hover = with_state_mut(|state| state.hover_hwnd).unwrap_or(std::ptr::null_mut());
    if hover.is_null() {
        return false;
    }
    let moved = unsafe {
        SetWindowPos(
            hover,
            std::ptr::null_mut(),
            rect.left,
            rect.top,
            side,
            side,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
    if moved == 0 || present_layered(hover, &presentation).is_err() {
        return false;
    }
    unsafe { ShowWindow(hover, SW_SHOWNOACTIVATE) };
    with_state_mut(|state| {
        state.hover_visible = true;
        state.hover_dpi = dpi;
    });
    true
}

/// Keep the visible hover dial live after a minute/refresh. Errors only hide
/// this optional preview; they never fail the main clock.
fn refresh_visible_hover_preview() {
    let target = with_state_mut(|state| {
        if state.hover_visible && !state.hover_hwnd.is_null() {
            Some((state.hover_hwnd, state.hover_dpi, state.hover_point))
        } else {
            None
        }
    })
    .flatten();
    let Some((hover, dpi, point)) = target else {
        return;
    };
    if dpi == 0 {
        hide_hover_preview();
        return;
    }
    let Some(point) = point else {
        hide_hover_preview();
        return;
    };
    let Some((_monitor, work)) = monitor_rects_at(point) else {
        hide_hover_preview();
        return;
    };
    let prepared = with_state_mut(|state| state.preview_presentation(dpi, HOVER_LOGICAL_SIDE));
    match prepared {
        Some(Ok(presentation)) => {
            // Keep the same work-area fit on every minute refresh, otherwise
            // the preview would grow back over the taskbar cursor.
            let Some(presentation) = hover_fit_presentation(presentation, &work) else {
                hide_hover_preview();
                return;
            };
            if present_layered(hover, &presentation).is_err() {
                hide_hover_preview();
            }
        }
        _ => hide_hover_preview(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoverAction {
    Idle,
    Hide,
    Check,
    Show,
}

fn pointer_button_down() -> bool {
    unsafe {
        let left = GetAsyncKeyState(VK_LBUTTON as i32) as u16;
        let right = GetAsyncKeyState(VK_RBUTTON as i32) as u16;
        // High bit: currently held. Low bit: pressed since the previous poll,
        // which catches a quick click that begins and ends between two ticks.
        (left & 0x8001) != 0 || (right & 0x8001) != 0
    }
}

/// Light hover poll: GetCursorPos, a cheap tray check, and after the cursor
/// has been still for HOVER_DWELL_TICKS polls one MSAA name probe. A foreign
/// non-empty name is trusted and suppresses the DWM fallback for this point.
/// No global hooks are used and Explorer is not polled on every tick.
fn hover_tick(hwnd: HWND) {
    if with_state_mut(|state| state.calendar_hidden).unwrap_or(false) {
        hide_hover_preview();
        return;
    }
    let mut point = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut point) } == 0 {
        let _ = with_state_mut(|state| {
            state.hover_point = None;
            state.hover_ticks = 0;
            state.hover_checked = false;
            state.hover_match = false;
            state.hover_suppressed = false;
            state.hover_foreign = false;
            state.hover_invalidated = false;
        });
        hide_hover_preview();
        return;
    }
    let root = taskbar_root_at(point);
    let pressed = pointer_button_down();

    let action = with_state_mut(|state| {
        if state.fatal || state.calendar_hidden {
            return HoverAction::Idle;
        }
        if root.is_none() {
            state.hover_point = None;
            state.hover_ticks = 0;
            state.hover_checked = false;
            state.hover_match = false;
            state.hover_suppressed = false;
            state.hover_foreign = false;
            state.hover_invalidated = false;
            return HoverAction::Hide;
        }
        let same_point = state
            .hover_point
            .map(|previous| previous.x == point.x && previous.y == point.y)
            .unwrap_or(false);
        if !same_point {
            state.hover_point = Some(point);
            state.hover_ticks = 0;
            state.hover_checked = false;
            state.hover_match = false;
            state.hover_suppressed = false;
            state.hover_foreign = false;
            state.hover_invalidated = false;
            return HoverAction::Hide;
        }
        if state.hover_suppressed {
            return HoverAction::Idle;
        }
        if pressed {
            // Do not compete with the taskbar click that minimizes or restores
            // the clock. Stay quiet until the cursor moves to a new spot.
            state.hover_suppressed = true;
            state.hover_checked = false;
            state.hover_match = false;
            state.hover_ticks = 0;
            state.hover_foreign = false;
            state.hover_invalidated = false;
            return HoverAction::Hide;
        }
        if !state.hover_checked {
            state.hover_ticks = state.hover_ticks.saturating_add(1);
            if state.hover_ticks >= HOVER_DWELL_TICKS {
                return HoverAction::Check;
            }
            return HoverAction::Idle;
        }
        if state.hover_match && !state.hover_visible {
            HoverAction::Show
        } else {
            HoverAction::Idle
        }
    });

    match action {
        Some(HoverAction::Hide) => hide_hover_preview(),
        Some(HoverAction::Check) => {
            let probe = probe_w_clock_taskbar_entry(point);
            let (accepted, invalidate) = with_state_mut(|state| {
                if state.hover_point.map(|p| p.x == point.x && p.y == point.y).unwrap_or(false) {
                    state.hover_checked = true;
                    state.hover_match = probe == HoverProbe::Match;
                    state.hover_foreign = probe == HoverProbe::Foreign;
                    let invalidate = probe == HoverProbe::Unknown
                        && !state.hover_invalidated
                        && !state.fatal;
                    if invalidate {
                        state.hover_invalidated = true;
                    }
                    (probe == HoverProbe::Match && !state.fatal, invalidate)
                } else {
                    (false, false)
                }
            })
            .unwrap_or((false, false));
            if invalidate {
                // Cached DWM thumbnail may not be requested otherwise. Exactly
                // one forced request per stationary point, never in its handler.
                let _ = unsafe { DwmInvalidateIconicBitmaps(hwnd) };
            }
            if accepted {
                if let Some(root) = root {
                    if !show_hover_preview(point, root) {
                        let _ = with_state_mut(|state| state.hover_match = false);
                    }
                }
            }
        }
        Some(HoverAction::Show) => {
            if let Some(root) = root {
                if !show_hover_preview(point, root) {
                    let _ = with_state_mut(|state| state.hover_match = false);
                }
            }
        }
        Some(HoverAction::Idle) | None => {}
    }
}

/// The DWM thumbnail request is a fallback signal that works even when MSAA
/// cannot name the taskbar button. It is honored only while the pointer is on
/// the tray band, not after a reliable foreign name, and not in Alt+Tab.
fn dwm_fallback_accepts(
    hover_point: Option<POINT>,
    current: POINT,
    foreign: bool,
    suppressed: bool,
) -> bool {
    !foreign
        && !suppressed
        && hover_point
            .map(|p| p.x == current.x && p.y == current.y)
            .unwrap_or(false)
}

fn taskbar_hover_from_dwm() {
    let mut point = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return;
    }
    let Some(root) = taskbar_root_at(point) else {
        return;
    };
    let accepted = with_state_mut(|state| {
        if state.fatal || state.hover_visible {
            return false;
        }
        if !dwm_fallback_accepts(
            state.hover_point,
            point,
            state.hover_foreign,
            state.hover_suppressed,
        ) {
            return false;
        }
        // Keep the fallback result across subsequent hover ticks: the same
        // stationary point is now marked checked+matched.
        state.hover_checked = true;
        state.hover_match = true;
        state.hover_ticks = HOVER_DWELL_TICKS;
        true
    })
    .unwrap_or(false);
    if !accepted {
        return;
    }
    if !show_hover_preview(point, root) {
        let _ = with_state_mut(|state| state.hover_match = false);
    }
}

struct OwnedIcon(HICON);
impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { DestroyIcon(self.0) };
        }
    }
}

fn distance_to_segment(px: f64, py: f64, bx: f64, by: f64) -> f64 {
    let length_squared = bx * bx + by * by;
    if length_squared == 0.0 {
        return (px * px + py * py).sqrt();
    }
    let t = ((px * bx + py * by) / length_squared).clamp(0.0, 1.0);
    let ex = px - t * bx;
    let ey = py - t * by;
    (ex * ex + ey * ey).sqrt()
}

/// One supersample of the distinctive W-Clock icon: a paper disc, ink rim and
/// the same red pointer language as the dial (hands at ten past ten).
fn clock_icon_sample(x: f64, y: f64, size: f64) -> Option<[u8; 4]> {
    let half = size / 2.0;
    let dx = x - half;
    let dy = y - half;
    let radius = size * 0.48;
    let distance = (dx * dx + dy * dy).sqrt();
    if distance > radius {
        return None;
    }
    let ink = [54_u8, 44, 30, 255]; // premultiplied BGRA of ink (30, 44, 54)
    let paper = [240_u8, 250, 255, 255];
    let red = [36_u8, 62, 207, 255];
    if distance > radius - (size * 0.075).max(0.8) {
        return Some(ink);
    }

    let minute_angle = 60.0_f64.to_radians();
    let minute_x = minute_angle.sin() * size * 0.35;
    let minute_y = -minute_angle.cos() * size * 0.35;
    if distance_to_segment(dx, dy, minute_x, minute_y) <= (size * 0.055).max(0.9) {
        return Some(red);
    }

    let hour_angle = 305.0_f64.to_radians();
    let hour_x = hour_angle.sin() * size * 0.23;
    let hour_y = -hour_angle.cos() * size * 0.23;
    if distance_to_segment(dx, dy, hour_x, hour_y) <= (size * 0.095).max(1.2) {
        return Some(ink);
    }

    if distance <= size * 0.06 {
        return Some(ink);
    }
    Some(paper)
}

/// Draw the tiny clock icon at 4x4 supersampling into premultiplied BGRA.
fn clock_icon_bgra(size: u32) -> Vec<u8> {
    let sub = 4_u32;
    let total = f64::from(sub * sub);
    let mut out = vec![0_u8; (size as usize) * (size as usize) * 4];
    let size_f = f64::from(size);
    for y in 0..size {
        for x in 0..size {
            let mut sum = [0.0_f64; 4];
            for sy in 0..sub {
                for sx in 0..sub {
                    let fx = f64::from(x) + (f64::from(sx) + 0.5) / f64::from(sub);
                    let fy = f64::from(y) + (f64::from(sy) + 0.5) / f64::from(sub);
                    if let Some(sample) = clock_icon_sample(fx, fy, size_f) {
                        for channel in 0..4 {
                            sum[channel] += f64::from(sample[channel]);
                        }
                    }
                }
            }
            let index = ((y as usize) * (size as usize) + x as usize) * 4;
            for channel in 0..4 {
                out[index + channel] = (sum[channel] / total).round() as u8;
            }
        }
    }
    out
}

/// Build a small real HICON for the taskbar/Alt+Tab (color DIB plus zero mask).
fn make_clock_icon(size: u32) -> Option<OwnedIcon> {
    let pixels = clock_icon_bgra(size);
    let color = bitmap_from_bgra(size, size, &pixels)?;
    let stride = ((size as usize + 15) / 16) * 2;
    let mask_bytes = stride.checked_mul(size as usize)?;
    let mask_bits = vec![0_u8; mask_bytes];
    let mask = unsafe {
        CreateBitmap(
            size as i32,
            size as i32,
            1,
            1,
            mask_bits.as_ptr() as *const c_void,
        )
    };
    if mask.is_null() {
        return None;
    }
    let mask = OwnedBitmap(mask);
    let info = ICONINFO {
        fIcon: 1,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask.0,
        hbmColor: color.0,
    };
    let icon = unsafe { CreateIconIndirect(&info) };
    if icon.is_null() {
        None
    } else {
        Some(OwnedIcon(icon))
    }
}

fn load_font_bytes() -> Result<Vec<u8>, String> {
    let mut failures = Vec::new();
    for candidate in paper::SYSTEM_FONT_CANDIDATES {
        match std::fs::read(candidate) {
            Ok(bytes) if !bytes.is_empty() => return Ok(bytes),
            Ok(_) => failures.push(format!("{candidate}: empty file")),
            Err(error) => failures.push(format!("{candidate}: {error}")),
        }
    }
    Err(format!(
        "no usable system font found; tried {}",
        failures.join("; ")
    ))
}

/// The result returned for a handled WM_POWERBROADCAST. Both resume codes get
/// TRUE; other power broadcasts are left to DefWindowProc.
fn resume_result_code(wparam: WPARAM) -> Option<LRESULT> {
    if wparam == PBT_APMRESUMEAUTOMATIC as WPARAM || wparam == PBT_APMRESUMESUSPEND as WPARAM {
        Some(1)
    } else {
        None
    }
}

/// The single place that decides which messages mean «the local clock may have changed».
fn is_clock_refresh_message(msg: u32, wparam: WPARAM) -> bool {
    match msg {
        WM_TIMECHANGE | WM_SETTINGCHANGE => true,
        WM_POWERBROADCAST => resume_result_code(wparam).is_some(),
        _ => false,
    }
}

fn do_refresh(hwnd: HWND) {
    if !matches!(with_state_mut(|state| state.fatal), Some(false)) {
        return;
    }
    // Remember which coordinator view this attempt is about. Even when the
    // frame fails (or the window has to be hidden), that view version is
    // handled and must not be re-posted immediately over and over. It is not
    // marked as published: the frame's own version stays the last shown one.
    let attempted = with_state_mut(|state| {
        state.calendar_view().map_or(0, |view| view.version)
    })
    .unwrap_or(0);
    let outcome = refresh_once(hwnd);
    with_state_mut(|state| {
        state.calendar_handled_version = state.calendar_handled_version.max(attempted);
    });
    if let Err(error) = outcome {
        let (keep_working_frame, calendar_at_risk) = with_state_mut(|state| {
            (state.frame.is_some(), state.calendar_surface_at_risk())
        })
        .unwrap_or((false, false));
        if keep_working_frame {
            eprintln!("w-clock: не удалось обновить кадр: {error}");
            // A failed presentation leaves the old surface in place. Never
            // keep a calendar tooltip over a frame that did not update.
            hide_calendar_tooltip(hwnd);
            if calendar_at_risk {
                // A revoked / new-week calendar must not remain on the real
                // surface just because the normal frame failed to render or
                // present. The surface risk is tracked separately from the
                // adopted frame (which may already look local after an iconic
                // adoption that skipped present_layered).
                calendar_safe_fallback(hwnd);
            }
            let retry = with_state_mut(|state| state.delay)
                .flatten()
                .unwrap_or(Duration::from_secs(60));
            let _ = unsafe { SetTimer(hwnd, TIMER_MINUTE, delay_millis(retry).max(1000), None) };
        } else {
            fail_window(hwnd, &error);
        }
    }
}

/// A frame without any calendar layer, used when a revocation or a week
/// change could not be shown normally. If even that frame cannot be built or
/// presented the window is hidden (and hover/DWM stop exposing the old frame)
/// until a later refresh succeeds.
fn calendar_safe_fallback(hwnd: HWND) {
    let prepared = with_state_mut(|state| state.prepare_safe_view());
    let prepared = match prepared {
        Some(Ok(prepared)) => prepared,
        _ => {
            hide_for_calendar_recovery(hwnd);
            return;
        }
    };
    let was_hidden = with_state_mut(|state| state.calendar_hidden).unwrap_or(false);
    let is_iconic = unsafe { IsIconic(hwnd) } != 0;
    if refresh_must_present(is_iconic, was_hidden) {
        if present_layered(hwnd, &prepared.presentation).is_err() {
            hide_for_calendar_recovery(hwnd);
            return;
        }
        // The safe frame carries no calendar layer at all.
        with_state_mut(|state| state.note_surface_presented(false));
    }
    let delay = prepared.delay;
    if with_state_mut(move |state| state.adopt_view(prepared)).is_none() {
        hide_for_calendar_recovery(hwnd);
        return;
    }
    let _ = unsafe { DwmInvalidateIconicBitmaps(hwnd) };
    let _ = unsafe { SetTimer(hwnd, TIMER_MINUTE, delay_millis(delay).max(1000), None) };
    match recovery_show_after_present(was_hidden, is_iconic) {
        RecoveryShow::None => {}
        RecoveryShow::Normal => {
            with_state_mut(|state| state.calendar_hidden = false);
            unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        }
        RecoveryShow::Minimized => {
            with_state_mut(|state| state.calendar_hidden = false);
            unsafe { ShowWindow(hwnd, SW_SHOWMINNOACTIVE) };
        }
    }
    hide_hover_preview();
    refresh_calendar_tooltip(hwnd, true);
}

/// Hide the window and its hover preview until a refresh succeeds again.
/// The old pixel buffer stays only for recovery; DWM/hover refuse to serve it
/// while this flag is set. A hidden window that is also minimized is not
/// lost: a later successful refresh presents its frame in place and gives it
/// back to the taskbar still minimized (SW_SHOWMINNOACTIVE), without
/// restoring it or revealing the old surface.
fn hide_for_calendar_recovery(hwnd: HWND) {
    with_state_mut(|state| state.calendar_hidden = true);
    unsafe { ShowWindow(hwnd, SW_HIDE) };
    let _ = unsafe { DwmInvalidateIconicBitmaps(hwnd) };
    hide_hover_preview();
    hide_calendar_tooltip(hwnd);
}

/// A present/prepare path other than do_refresh failed (wheel, DPI change,
/// dialog preview). If the real surface may still show calendar layers, run
/// the same safe fallback/hide decision as do_refresh.
fn calendar_surface_failure(hwnd: HWND) {
    hide_calendar_tooltip(hwnd);
    let at_risk = with_state_mut(|state| state.calendar_surface_at_risk()).unwrap_or(false);
    if at_risk {
        calendar_safe_fallback(hwnd);
    }
}

/// Re-read the source, rebuild the whole snapshot and ring-aware frame, present
/// it, then arm the one-shot minute timer from the fresh delay. No accumulated
/// minute count. State is adopted only after the new frame was presented, so a
/// failed frame leaves the working frame and set in place.
fn refresh_once(hwnd: HWND) -> Result<bool, String> {
    let prepared = with_state_mut(|state| state.prepare_view());
    let prepared = match prepared {
        None => return Ok(false),
        Some(Ok(prepared)) => prepared,
        Some(Err(error)) => return Err(error),
    };
    let was_hidden = with_state_mut(|state| state.calendar_hidden).unwrap_or(false);
    let is_iconic = unsafe { IsIconic(hwnd) } != 0;
    // While minimized the visible layered surface is not on screen. Keep the
    // freshly rendered frame for DWM/hover, skip the costly main present, and
    // let the WM_SIZE restore below do a full present again. A hidden window
    // in recovery is the exception: it must be presented before it can be
    // given back to the taskbar (still minimized).
    if refresh_must_present(is_iconic, was_hidden) {
        present_layered(hwnd, &prepared.presentation)?;
        // Only a successful present changes what the real surface contains.
        let shows_calendar = prepared.shows_calendar();
        with_state_mut(|state| state.note_surface_presented(shows_calendar));
    }
    let delay = prepared.delay;
    // Keep exactly the frame just presented: DWM thumbnail requests are answered
    // from this premultiplied BGRA buffer, with no screen capture involved.
    if with_state_mut(move |state| state.adopt_view(prepared)).is_none() {
        return Err("window state disappeared while storing the presented frame".to_owned());
    }
    match recovery_show_after_present(was_hidden, is_iconic) {
        RecoveryShow::None => {}
        RecoveryShow::Normal => {
            with_state_mut(|state| state.calendar_hidden = false);
            unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        }
        RecoveryShow::Minimized => {
            // Do not restore/minimize state: only give the taskbar presence
            // back, minimized, after the fresh frame was presented.
            with_state_mut(|state| state.calendar_hidden = false);
            unsafe { ShowWindow(hwnd, SW_SHOWMINNOACTIVE) };
        }
    }
    let _ = unsafe { DwmInvalidateIconicBitmaps(hwnd) };
    if unsafe { SetTimer(hwnd, TIMER_MINUTE, delay_millis(delay), None) } == 0 {
        return Err(format!(
            "SetTimer failed (GetLastError={})",
            unsafe { GetLastError() }
        ));
    }
    refresh_visible_hover_preview();
    refresh_calendar_tooltip(hwnd, true);
    Ok(true)
}

/// The one-second (actually half-second) watchdog catches timezone changes that
/// are announced by neither WM_TIMECHANGE nor WM_SETTINGCHANGE, and a repeated
/// DST local hour whose wall reading repeats while the real UTC minute moved on.
fn watchdog_tick(hwnd: HWND) {
    // Drain bounded-queue refusals and service a notification whose
    // PostMessage failed (lost-wakeup fallback), then watch the clock.
    with_state_mut(|state| state.calendar_watchdog());
    let changed = with_state_mut(|state| {
        if state.fatal {
            return false;
        }
        let sample = state.source.sample();
        match state.local {
            Some(previous) => {
                visible_local_key(&previous) != visible_local_key(&sample.local)
                    || state.utc_minute != Some(sample.utc_minute)
            }
            None => true,
        }
    });
    let view_due =
        with_state_mut(|state| !state.fatal && state.calendar_view_due()).unwrap_or(false);
    if changed == Some(true) {
        // Date / wall-clock / UTC change (not caught by a Windows message).
        with_state_mut(|state| state.calendar_tick());
        do_refresh(hwnd);
    } else if view_due {
        // Service a notification whose PostMessage was lost or refused.
        do_refresh(hwnd);
    }
}

fn fail_window(hwnd: HWND, message: &str) {
    let first = with_state_mut(|state| {
        if state.fatal {
            false
        } else {
            state.fatal = true;
            state.exit_code = 1;
            true
        }
    });
    if first != Some(true) {
        return;
    }
    // Make sure a modal error dialog cannot re-enter another refresh: fatal is
    // already set and both timers are gone before report_error may show a box.
    unsafe {
        KillTimer(hwnd, TIMER_MINUTE);
        KillTimer(hwnd, TIMER_WATCHDOG);
        KillTimer(hwnd, TIMER_HOVER);
        KillTimer(hwnd, TIMER_CALENDAR_TOOLTIP);
    }
    // Synchronously cut calendar delivery before this HWND is destroyed.
    with_state_mut(|state| state.close_calendar());
    hide_calendar_tooltip(hwnd);
    report_error(message);
    unsafe {
        DestroyWindow(hwnd);
    }
}

fn on_destroy(hwnd: HWND) {
    // T-008: the account dialog is an owned window; destroy it before the
    // main window state and the calendar bridge go away.
    calendar_dialog::close();
    // First of all: no calendar notification may reach this HWND any more.
    with_state_mut(|state| state.close_calendar());
    unsafe {
        KillTimer(hwnd, TIMER_MINUTE);
        KillTimer(hwnd, TIMER_WATCHDOG);
        KillTimer(hwnd, TIMER_HOVER);
        KillTimer(hwnd, TIMER_CALENDAR_TOOLTIP);
    }
    let hover = with_state_mut(|state| {
        let hover = state.hover_hwnd;
        state.hover_hwnd = std::ptr::null_mut();
        state.hover_visible = false;
        hover
    })
    .unwrap_or(std::ptr::null_mut());
    if !hover.is_null() && hover != hwnd {
        unsafe { DestroyWindow(hover) };
    }
    destroy_calendar_tooltip();
    let exit_code = with_state_mut(|state| state.exit_code).unwrap_or(0);
    unsafe { PostQuitMessage(exit_code) };
}

/// WM_SIZE state for the taskbar minimize/restore cycle: `(is_now_minimized,
/// restored_now)`. A restore forces a fresh clock read below.
fn minimize_transition(was_minimized: bool, wparam: WPARAM) -> (bool, bool) {
    let now_minimized = wparam == SIZE_MINIMIZED as WPARAM;
    (now_minimized, was_minimized && !now_minimized)
}

fn on_size(hwnd: HWND, wparam: WPARAM) {
    let transition = with_state_mut(|state| {
        let transition = minimize_transition(state.minimized, wparam);
        state.minimized = transition.0;
        transition
    });
    let Some((minimized, restored_now)) = transition else {
        return;
    };
    if minimized {
        hide_calendar_tooltip(hwnd);
    }
    if restored_now {
        do_refresh(hwnd);
    }
}

fn on_timer(hwnd: HWND, wparam: WPARAM) {
    match wparam {
        TIMER_MINUTE => {
            // The minute timer is a time event for the calendar coordinator;
            // it must not be sent from the view-notification refresh path
            // (that would publish another version and loop).
            with_state_mut(|state| state.calendar_tick());
            do_refresh(hwnd)
        }
        TIMER_WATCHDOG => watchdog_tick(hwnd),
        TIMER_HOVER => hover_tick(hwnd),
        TIMER_CALENDAR_TOOLTIP => calendar_tooltip_poll(hwnd),
        _ => {}
    }
}

/// Startup helper: adopt the actual monitor DPI when it differs from the
/// system DPI used for the first Renderer. The following refresh presents the
/// ring-aware frame at the new DPI around the old window centre.
fn apply_new_dpi(_hwnd: HWND, new_dpi: u32, _x: i32, _y: i32) -> Result<(), String> {
    if new_dpi == 0 {
        return Ok(());
    }
    match with_state_mut(|state| state.set_dpi(new_dpi)) {
        None => Ok(()),
        Some(result) => result,
    }
}

/// WM_DPICHANGED: stage a renderer and view at the new DPI first, present it,
/// then adopt. The frame is centred by UpdateLayeredWindow from the actual
/// pixel size, so the ring stack grows around the same centre at any DPI.
fn handle_dpi_changed(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> Result<(), String> {
    if lparam == 0 {
        return Ok(());
    }
    let new_dpi = (wparam & 0xffff) as u32;
    if new_dpi == 0 {
        return Ok(());
    }
    let staged = with_state_mut(|state| -> Option<Result<Option<(paper::Renderer, PreparedView)>, String>> {
        if state.dpi == new_dpi {
            return Some(Ok(None));
        }
        let renderer = match paper::Renderer::new(state.font_bytes.clone(), new_dpi) {
            Ok(renderer) => renderer,
            Err(error) => return Some(Err(error.to_string())),
        };
        let view = state.prepare_with_renderer(&renderer, state.diameter_logical_px);
        Some(view.map(|view| Some((renderer, view))))
    });
    let Some(staged) = staged.flatten() else {
        return Ok(());
    };
    let (renderer, view) = match staged {
        Err(error) => return Err(error),
        Ok(None) => return Ok(()),
        Ok(Some(staged)) => staged,
    };
    present_layered(hwnd, &view.presentation)?;
    let shows_calendar = view.shows_calendar();
    with_state_mut(|state| state.note_surface_presented(shows_calendar));
    let delay = view.delay;
    let installed = with_state_mut(move |state| {
        state.renderer = renderer;
        state.dpi = new_dpi;
        state.adopt_view(view);
    });
    if installed.is_none() {
        return Err("window state disappeared during the DPI change".to_owned());
    }
    let _ = unsafe { DwmInvalidateIconicBitmaps(hwnd) };
    if unsafe { SetTimer(hwnd, TIMER_MINUTE, delay_millis(delay), None) } == 0 {
        return Err(format!(
            "SetTimer failed after DPI change (GetLastError={})",
            unsafe { GetLastError() }
        ));
    }
    refresh_visible_hover_preview();
    refresh_calendar_tooltip(hwnd, true);
    Ok(())
}

/// One wheel step. The candidate diameter is rendered before it is adopted and
/// presented through UpdateLayeredWindow (centred by actual frame size); if
/// the larger ring stack cannot be built, the working frame and diameter stay.
fn handle_wheel(hwnd: HWND, wparam: WPARAM) {
    let delta = ((wparam >> 16) & 0xffff) as u16 as i16 as i32;
    if delta == 0 {
        return;
    }
    // The pointer is over the visible list, or still on the original calendar
    // band with a next/previous page to reveal: consume the wheel in the list
    // and keep the clock diameter fixed. Outside those positions (including a
    // band at the end of its list) the ordinary zoom below stays in charge.
    if calendar_tooltip_wheel_should_scroll(hwnd, delta) {
        calendar_tooltip_wheel(hwnd, delta);
        return;
    }
    let staged = with_state_mut(|state| -> Option<(f32, Result<PreparedView, String>)> {
        if state.fatal {
            return None;
        }
        let next = zoom_diameter_logical_px(state.diameter_logical_px, delta);
        if next.to_bits() == state.diameter_logical_px.to_bits() {
            return None;
        }
        Some((next, state.prepare_view_for(state.active_list(), next)))
    });
    let Some((next, prepared)) = staged.flatten() else {
        return;
    };
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            eprintln!("w-clock: масштаб не изменён: {error}");
            // A failed candidate must not hide an old calendar surface.
            calendar_surface_failure(hwnd);
            return;
        }
    };
    if let Err(error) = present_layered(hwnd, &prepared.presentation) {
        eprintln!("w-clock: масштаб не изменён: {error}");
        calendar_surface_failure(hwnd);
        return;
    }
    let shows_calendar = prepared.shows_calendar();
    with_state_mut(|state| state.note_surface_presented(shows_calendar));
    let delay = prepared.delay;
    let installed = with_state_mut(move |state| {
        state.diameter_logical_px = next;
        state.adopt_view(prepared);
    });
    if installed.is_none() {
        return;
    }
    let _ = unsafe { DwmInvalidateIconicBitmaps(hwnd) };
    if unsafe { SetTimer(hwnd, TIMER_MINUTE, delay_millis(delay), None) } == 0 {
        eprintln!("w-clock: не удалось перезапустить минутный таймер после масштабирования");
    }
    refresh_visible_hover_preview();
    refresh_calendar_tooltip(hwnd, true);
}

/// "Расписания…" belongs to the live clock only; --demo exposes neither the
/// item nor any path to the dialog or the user's storage.
fn schedules_menu_enabled(demo_enabled: bool) -> bool {
    !demo_enabled
}

/// "Красная дуга недели" also belongs to the live clock only: --demo never
/// reads or writes the saved week-arc preference.
fn week_arc_menu_enabled(demo_enabled: bool) -> bool {
    !demo_enabled
}

/// Checked when the red week arc is currently shown, plain otherwise.
fn week_arc_menu_flags(show_week_arc: bool) -> u32 {
    MF_STRING | if show_week_arc { MF_CHECKED } else { 0 }
}

/// Save the opposite week-arc state and adopt only that boolean in the
/// current window state. The saved schedules and any preview draft stay as
/// they are: the dialog preview is never written by this toggle.
fn toggle_week_arc_setting(state: &mut ShellState) -> Result<bool, String> {
    if state.demo_enabled {
        return Err("В режиме --demo настройка красной дуги недели не сохраняется".to_owned());
    }
    let storage = state
        .storage
        .clone()
        .ok_or_else(|| "хранилище настроек недоступно".to_owned())?;
    let expected = state.show_week_arc;
    let value = !expected;
    storage
        .save_week_arc_if_unchanged(expected, value)
        .map_err(|error| error.to_string())?;
    state.show_week_arc = value;
    Ok(value)
}

/// Toggle from the context menu: write the independent boolean first, then
/// re-render and present the current view (saved list or still-open preview).
fn toggle_week_arc(hwnd: HWND) -> Result<(), String> {
    let staged = with_state_mut(|state| toggle_week_arc_setting(state));
    match staged {
        None => return Err("window state is unavailable".to_owned()),
        Some(Ok(_)) => {}
        Some(Err(error)) => return Err(error),
    }
    match refresh_once(hwnd) {
        Ok(true) => Ok(()),
        Ok(false) => Err("window state is unavailable".to_owned()),
        Err(error) => Err(format!(
            "Настройка сохранена, но не удалось обновить кадр: {error}"
        )),
    }
}

fn show_context_menu(hwnd: HWND) {
    let (schedules_enabled, week_arc_enabled, show_week_arc) =
        with_state_mut(|state| {
            (
                schedules_menu_enabled(state.demo_enabled),
                week_arc_menu_enabled(state.demo_enabled),
                state.show_week_arc,
            )
        })
        .unwrap_or((false, false, false));
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        if week_arc_enabled {
            let week_arc_text = wide("Красная дуга недели");
            let flags = week_arc_menu_flags(show_week_arc);
            if AppendMenuW(menu, flags, MENU_WEEK_ARC, week_arc_text.as_ptr()) == 0 {
                DestroyMenu(menu);
                return;
            }
        }
        if schedules_enabled {
            let schedules_text = wide("Расписания…");
            if AppendMenuW(menu, MF_STRING, MENU_SCHEDULES, schedules_text.as_ptr()) == 0 {
                DestroyMenu(menu);
                return;
            }
            // T-008: ПКМ → Календари → Подключить Яндекс… — the one modeless
            // account window. --demo never exposes this path.
            let calendars_menu = CreatePopupMenu();
            if calendars_menu.is_null() {
                DestroyMenu(menu);
                return;
            }
            let connect_text = wide("Подключить Яндекс…");
            if AppendMenuW(
                calendars_menu,
                MF_STRING,
                MENU_CALENDAR_CONNECT,
                connect_text.as_ptr(),
            ) == 0
            {
                DestroyMenu(calendars_menu);
                DestroyMenu(menu);
                return;
            }
            // T-007: the same account manager is also reachable as
            // «Календари → Подключить Google…»; no Google password field exists.
            let google_text = wide("Подключить Google…");
            if AppendMenuW(
                calendars_menu,
                MF_STRING,
                MENU_GOOGLE_CONNECT,
                google_text.as_ptr(),
            ) == 0
            {
                DestroyMenu(calendars_menu);
                DestroyMenu(menu);
                return;
            }
            let calendars_text = wide("Календари");
            if AppendMenuW(
                menu,
                MF_STRING | MF_POPUP,
                calendars_menu as usize,
                calendars_text.as_ptr(),
            ) == 0
            {
                DestroyMenu(calendars_menu);
                DestroyMenu(menu);
                return;
            }
        }
        let exit_text = wide("Выход");
        if AppendMenuW(menu, MF_STRING, MENU_EXIT, exit_text.as_ptr()) == 0 {
            DestroyMenu(menu);
            return;
        }
        let mut point = POINT { x: 0, y: 0 };
        GetCursorPos(&mut point);
        SetForegroundWindow(hwnd);
        let command = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            point.x,
            point.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        let command = command as usize;
        // The calendar submenu has its own two commands: the route (never a
        // menu-id coincidence with the schedules dialog) decides the dialog
        // page and whether the explicit browser sign-in is started.
        if let Some(route) = calendar_menu_route(command) {
            match route {
                CalendarMenuRoute::YandexPage => {
                    // «Календари → Подключить Яндекс…»: the Yandex page of
                    // the one manager (an already-open window switches too).
                    if let Err(error) =
                        calendar_dialog::open_page(hwnd, calendar_dialog::CalendarPage::Yandex)
                    {
                        report_error(&format!("Не удалось открыть окно календарей: {error}"));
                    }
                }
                CalendarMenuRoute::GooglePageAndLogin => {
                    // The Google menu entry opens the GOOGLE page and starts
                    // the browser sign-in explicitly; no file is launched.
                    if let Err(error) = calendar_dialog::open_and_start_google_login(hwnd) {
                        report_error(&format!("Не удалось открыть окно календарей: {error}"));
                    }
                }
            }
            return;
        }
        match command {
            MENU_WEEK_ARC => {
                if let Err(error) = toggle_week_arc(hwnd) {
                    report_error(&format!(
                        "Не удалось переключить красную дугу недели: {error}"
                    ));
                }
            }
            MENU_SCHEDULES => open_schedules_dialog(hwnd),
            MENU_EXIT => {
                // Same synchronous cut as WM_CLOSE, before DestroyWindow.
                with_state_mut(|state| state.close_calendar());
                DestroyWindow(hwnd);
            }
            _ => {}
        }
    }
}

// ---- T-009 appearance preview ----------------------------------------------

/// Shared validation of a complete calendar appearance draft: the shared
/// gap/weekdays and every per-calendar style. Messages are safe categories.
fn validate_calendar_appearance_draft(draft: &CalendarAppearanceDraft) -> Result<(), String> {
    if let Err(error) = draft.appearance.validate() {
        return Err(format!("Оформление не применено: {error}."));
    }
    for row in &draft.collections {
        if let Err(error) = row.style.validate() {
            return Err(format!("Оформление не применено: {error}."));
        }
    }
    for row in &draft.google_collections {
        if let Err(error) = row.style.validate() {
            return Err(format!("Оформление не применено: {error}."));
        }
    }
    Ok(())
}

fn explain_appearance_preview_error(error: String) -> String {
    if error.contains("layout overflow") {
        // The frame would exceed the checked Paper/physical limit. Never
        // shrink or clamp: reject with a plain explanation and keep the old
        // frame and saved state byte-for-byte.
        return "Не удалось показать предпросмотр: стек колец не помещается в допустимый кадр. Уменьшите число видимых календарей, толщину или зазор; настройки не сжаты и не сохранены.".to_owned();
    }
    format!("Не удалось показать предпросмотр: {error}")
}

/// Show the dialog-owned appearance draft over the FRESH coordinator view in
/// every renderer path. It never mutates the coordinator, store, cache or the
/// network: the draft lives only in ShellState and is applied to a local copy
/// of the current immutable view. On any error nothing is installed.
pub(crate) fn preview_calendar_appearance(
    owner: HWND,
    draft: &CalendarAppearanceDraft,
) -> Result<(), String> {
    if !with_state_mut(|state| !state.demo_enabled).unwrap_or(false) {
        return Err("В режиме --demo оформление календарей недоступно".to_owned());
    }
    validate_calendar_appearance_draft(draft)?;
    let staged = with_state_mut(|state| {
        let ring_order = state.effective_ring_order().to_vec();
        state.prepare_view_for_with_appearance(
            state.active_list(),
            state.diameter_logical_px,
            Some(draft),
            &ring_order,
        )
    });
    let prepared = match staged {
        None => return Err("window state is unavailable".to_owned()),
        Some(Ok(prepared)) => prepared,
        Some(Err(error)) => {
            hide_calendar_tooltip(owner);
            return Err(explain_appearance_preview_error(error));
        }
    };
    let shows_calendar = prepared.shows_calendar();
    let delay = prepared.delay;
    // Arm/replace the minute timer BEFORE the frame and draft are installed.
    // If Windows refuses the timer, "not shown" is truthful: the old layered
    // frame, the ShellState preview copy and the dialog's previewing flag are
    // still untouched. The previous timer is not killed. Only a timer that is
    // in place is followed by present+adopt, so no installed frame can report
    // Err and get mislabelled as "предпросмотр не показан" in the dialog.
    if unsafe { SetTimer(owner, TIMER_MINUTE, delay_millis(delay), None) } == 0 {
        return Err(format!(
            "Не удалось подготовить минутный таймер для предпросмотра: SetTimer failed (GetLastError={})",
            unsafe { GetLastError() }
        ));
    }
    if let Err(error) = present_layered(owner, &prepared.presentation) {
        calendar_surface_failure(owner);
        return Err(format!("Не удалось показать предпросмотр: {error}"));
    }
    let installed = with_state_mut(move |state| {
        state.note_surface_presented(shows_calendar);
        state.calendar_appearance_draft = Some(draft.clone());
        state.adopt_view(prepared);
    });
    if installed.is_none() {
        return Err("window state disappeared during the appearance preview".to_owned());
    }
    let _ = unsafe { DwmInvalidateIconicBitmaps(owner) };
    refresh_visible_hover_preview();
    refresh_calendar_tooltip(owner, true);
    Ok(())
}

/// Validate and prepare the candidate frame for one local+calendar preview.
/// The fresh coordinator view is read through the ordinary
/// prepare_view_for_with_appearance path; both drafts stay dialog-owned and
/// are installed together only after a successful present.
fn prepare_rings_preview(
    state: &ShellState,
    draft: &ScheduleList,
    calendar: Option<&CalendarAppearanceDraft>,
    ring_order: &[String],
) -> Result<PreparedView, String> {
    draft.validate().map_err(|error| error.to_string())?;
    if let Some(calendar) = calendar {
        validate_calendar_appearance_draft(calendar)?;
    }
    state.prepare_view_for_with_appearance(draft, state.diameter_logical_px, calendar, ring_order)
}

/// The ONE preview path of the «Расписания…» dialog: a local schedule draft
/// plus (optional) calendar appearance draft go into one Paper frame. Both
/// drafts are stored in ShellState on success, so later frames, thumbnails and
/// the tooltip see exactly this variant. Validation/prepare/timer/present
/// errors install nothing: the previously accepted drafts and frame remain.
pub(crate) fn preview_rings_with_appearance(
    owner: HWND,
    draft: &ScheduleList,
    calendar: Option<&CalendarAppearanceDraft>,
    ring_order: Option<&[String]>,
) -> Result<(), String> {
    if !with_state_mut(|state| !state.demo_enabled).unwrap_or(false) {
        return Err("В режиме --demo расписания отключены".to_owned());
    }
    let staged = with_state_mut(|state| {
        let effective = ring_order
            .map(|order| order.to_vec())
            .unwrap_or_else(|| state.effective_ring_order().to_vec());
        (prepare_rings_preview(state, draft, calendar, &effective), effective)
    });
    let (prepared, effective_order) = match staged {
        None => return Err("window state is unavailable".to_owned()),
        Some((Ok(prepared), effective)) => (prepared, effective),
        Some((Err(error), _)) => {
            hide_calendar_tooltip(owner);
            return Err(error);
        }
    };
    let shows_calendar = prepared.shows_calendar();
    let delay = prepared.delay;
    if unsafe { SetTimer(owner, TIMER_MINUTE, delay_millis(delay), None) } == 0 {
        return Err(format!(
            "Не удалось подготовить минутный таймер для предпросмотра: SetTimer failed (GetLastError={})",
            unsafe { GetLastError() }
        ));
    }
    if let Err(error) = present_layered(owner, &prepared.presentation) {
        calendar_surface_failure(owner);
        return Err(error);
    }
    let installed = with_state_mut(move |state| {
        state.note_surface_presented(shows_calendar);
        state.adopt_rings_preview(draft, calendar, &effective_order, prepared);
    });
    if installed.is_none() {
        return Err("window state disappeared during the preview".to_owned());
    }
    let _ = unsafe { DwmInvalidateIconicBitmaps(owner) };
    refresh_visible_hover_preview();
    refresh_calendar_tooltip(owner, true);
    Ok(())
}

/// Cancel/confirm: drop ONLY the appearance draft and redraw the saved
/// appearance from the current immutable view. Network results, subscriptions,
/// login state and the coordinator view are untouched.
pub(crate) fn cancel_calendar_appearance_preview(owner: HWND) {
    let had = with_state_mut(|state| state.calendar_appearance_draft.take().is_some())
        .unwrap_or(false);
    if had {
        do_refresh(owner);
    }
}

/// Drop the draft without rendering. Used when the dialog/window is going
/// away: no old preview must remain in the state or in a later frame.
pub(crate) fn drop_calendar_appearance_preview() {
    let _ = with_state_mut(|state| state.calendar_appearance_draft = None);
}

// START_CONTRACT: preview_rings
//   PURPOSE: Validate a dialog-owned draft, render it at the current clock/DPI and show it immediately without saving it.
//   INPUTS: { owner: HWND - the clock window; draft: &ScheduleList - complete candidate list owned by the dialog }
//   OUTPUTS: { Result<(), String> - Err explains a validation/render/present failure; on Err the working frame and list stay }
//   SIDE_EFFECTS: on success adopts the draft as the live preview, updates the layered frame and metadata, rearms the minute timer; no disk writes
// END_CONTRACT: preview_rings
/// Legacy local-only wrapper kept for the demo-refusal test; the dialog now
/// previews through preview_rings_with_appearance with both drafts explicit.
#[allow(dead_code)]
pub(crate) fn preview_rings(owner: HWND, draft: &ScheduleList) -> Result<(), String> {
    if !with_state_mut(|state| !state.demo_enabled).unwrap_or(false) {
        return Err("В режиме --demo расписания отключены".to_owned());
    }
    draft.validate().map_err(|error| error.to_string())?;
    let prepared = match with_state_mut(|state| state.prepare_view_for(draft, state.diameter_logical_px))
    {
        None => return Err("window state is unavailable".to_owned()),
        Some(Err(error)) => {
            calendar_surface_failure(owner);
            return Err(error);
        }
        Some(Ok(prepared)) => prepared,
    };
    if let Err(error) = present_layered(owner, &prepared.presentation) {
        calendar_surface_failure(owner);
        return Err(error);
    }
    let shows_calendar = prepared.shows_calendar();
    with_state_mut(|state| state.note_surface_presented(shows_calendar));
    let delay = prepared.delay;
    let installed = with_state_mut(move |state| state.adopt_preview(draft, prepared));
    if installed.is_none() {
        return Err("window state disappeared during the preview".to_owned());
    }
    let _ = unsafe { DwmInvalidateIconicBitmaps(owner) };
    if unsafe { SetTimer(owner, TIMER_MINUTE, delay_millis(delay), None) } == 0 {
        return Err(format!(
            "SetTimer failed after preview (GetLastError={})",
            unsafe { GetLastError() }
        ));
    }
    refresh_visible_hover_preview();
    refresh_calendar_tooltip(owner, true);
    Ok(())
}

// START_CONTRACT: commit_rings
//   PURPOSE: Validate the dialog draft and atomically save it only while the stored list still equals the list this window loaded (optimistic guard), adopting it after the primary file was written.
//   INPUTS: { owner: HWND - the clock window; draft: &ScheduleList - complete candidate list owned by the dialog }
//   OUTPUTS: { Result<(), String> - Err explains a validation/storage/conflict failure and leaves the saved list untouched }
//   SIDE_EFFECTS: writes the user's schedule state only if storage still equals state.saved; on success replaces the saved list and clears the preview marker; a storage warning (primary saved, reserve missing) is shown without rollback
// END_CONTRACT: commit_rings
pub(crate) fn commit_rings(_owner: HWND, draft: &ScheduleList) -> Result<(), String> {
    if !with_state_mut(|state| !state.demo_enabled).unwrap_or(false) {
        return Err("В режиме --demo расписания отключены".to_owned());
    }
    draft.validate().map_err(|error| error.to_string())?;
    // The list this window's dialog was opened over is the optimistic
    // expectation: another window's saved changes make this Apply fail with a
    // conflict instead of silently overwriting them.
    let (expected, storage) = with_state_mut(|state| (state.saved.clone(), state.storage.clone()))
        .ok_or_else(|| "window state is unavailable".to_owned())?;
    let storage = storage.ok_or_else(|| "window state is unavailable".to_owned())?;
    let warning = storage
        .save_if_unchanged(&expected, draft)
        .map_err(|error| error.to_string())?;
    let installed = with_state_mut(|state| {
        state.saved = draft.clone();
        state.preview = None;
        state.preview_ring_order = None;
    });
    if installed.is_none() {
        return Err("window state disappeared while saving the schedule list".to_owned());
    }
    if let Some(warning) = warning {
        // The primary copy is already saved: adopt the draft, only tell the
        // user that the last-working reserve could not be refreshed.
        report_warning(&warning.message);
    }
    Ok(())
}

/// One edited Google draft row whose live session generation is no longer in
/// the fresh view cannot be delivered by build_update (it is intentionally
/// skipped there). The user must see that the edit was not saved instead of a
/// silent success; a stale row without a style difference has nothing to save.
fn stale_google_edit(draft: &CalendarAppearanceDraft, view: &CalendarView) -> bool {
    draft.google_collections.iter().any(|row| {
        let crate::calendar_sync::identity::CalendarAccountKey::Google(account) =
            &row.target.session.account
        else {
            return false;
        };
        let current = view.google_account(account).map(|view| view.calendar_session());
        if current
            .as_ref()
            .is_some_and(|live| row.target.is_current(live))
        {
            return false;
        }
        let current_visible = view.google_account(account).and_then(|account| {
            account
                .calendars
                .iter()
                .find(|calendar| calendar.collection_key(&account.account) == row.target.collection)
                .map(|calendar| calendar.visible)
        });
        view.style_for_key(&row.target.collection) != row.style
            || current_visible.is_some_and(|visible| visible != row.visible)
    })
}

/// Build the one atomic appearance update from a fresh view: per-calendar
/// visibility/colour/thickness changes and the shared appearance. A
/// fresh process-unique request id is assigned only when there is something to
/// save. Errors are safe Russian explanations, never payloads.
fn prepare_calendar_appearance_update(
    draft: &CalendarAppearanceDraft,
    view: &CalendarView,
) -> Result<Option<AppearanceUpdate>, String> {
    if stale_google_edit(draft, view) {
        return Err(
            "Сеанс Google устарел: закройте и снова откройте «Расписания…», затем повторите изменение."
                .to_owned(),
        );
    }
    let mut update = draft.build_update(view);
    // build_update walks only identities present in the fresh view. An edited
    // draft row whose identity vanished (removed calendar/profile, reconnected
    // profile id, old Google generation) would be silently skipped: its style
    // differs from the fresh view, yet it is not in the update. That is an
    // error, never a silent success or a no-op.
    if has_unapplied_calendar_style(draft, view, &update) {
        return Err(
            "Список календарей изменился, пока окно было открыто: изменённый стиль не может быть применён. Закройте и снова откройте «Расписания…»."
                .to_owned(),
        );
    }
    // The unified rings dialog owns every ring appearance edit: visibility,
    // colour, thickness, shared gap and weekdays all go through this one
    // atomic update. Nothing to save only when neither collections nor the
    // shared appearance differ from the fresh view.
    if update.has_no_collection_changes() && update.appearance == view.appearance {
        return Ok(None);
    }
    update.request = next_appearance_request();
    Ok(Some(update))
}

/// True when a draft row's style differs from the style the fresh view would
/// apply to that exact identity, yet the built update does not carry it.
/// `build_update` only walks identities present in the fresh view, so a
/// vanished Yandex collection/profile or a vanished/stale Google calendar
/// would otherwise be dropped silently and reported as "nothing to save".
fn has_unapplied_calendar_style(
    draft: &CalendarAppearanceDraft,
    view: &CalendarView,
    update: &AppearanceUpdate,
) -> bool {
    for row in &draft.collections {
        let live = view
            .profiles
            .iter()
            .find(|profile| {
                profile.profile == row.profile
                    && profile.key == row.key
                    && profile.principal == row.principal
            })
            .and_then(|profile| {
                profile
                    .collections
                    .iter()
                    .find(|collection| collection.href == row.href)
                    .map(|collection| (view.style_for(profile, collection), collection.visible))
            });
        match live {
            // The identity is present: both style and visibility must match.
            Some((live_style, live_visible))
                if live_style == row.style && live_visible == row.visible =>
            {
                continue;
            }
            // A vanished identity with the unchanged default style is the old
            // "nothing to save" situation (the style-only rule, no false error).
            None if row.style == crate::calendar_sync::appearance::CalendarStyle::default() => continue,
            _ => {}
        }
        let applied = update.collections.iter().any(|change| {
            Some(change.profile) == row.profile
                && change.principal == row.principal
                && change.href == row.href
                && change.style == row.style
                && change.visible == row.visible
        });
        if !applied {
            return true;
        }
    }
    for row in &draft.google_collections {
        let live_visible = view.google_accounts.iter().find_map(|account| {
            account
                .calendars
                .iter()
                .find(|calendar| calendar.collection_key(&account.account) == row.target.collection)
                .map(|calendar| calendar.visible)
        });
        let live_style = view.style_for_key(&row.target.collection);
        match live_visible {
            Some(visible) if visible == row.visible && live_style == row.style => continue,
            None if live_style == row.style => continue,
            _ => {}
        }
        let applied = update.google_collections.iter().any(|change| {
            change.target == row.target
                && change.style == row.style
                && change.visible == row.visible
        });
        if !applied {
            return true;
        }
    }
    false
}

/// Queue the calendar appearance part of «Расписания…» on a FRESH view of the
/// same coordinator. Ok(None) means there is nothing to save; Ok(Some(request))
/// is only a queued command — success needs the receipt of this exact id.
pub(crate) fn rings_calendar_apply_start(
    draft: &CalendarAppearanceDraft,
) -> Result<Option<u64>, String> {
    let (coordinator, view) = with_state_mut(|state| {
        let coordinator = state
            .calendar
            .as_ref()
            .and_then(|calendar| calendar.coordinator());
        let view = coordinator.as_ref().map(|coordinator| coordinator.view());
        (coordinator, view)
    })
    .unwrap_or((None, None));
    let coordinator =
        coordinator.ok_or_else(|| "Календари ещё запускаются или недоступны.".to_owned())?;
    let view = view.ok_or_else(|| "Календари ещё запускаются или недоступны.".to_owned())?;
    let Some(update) = prepare_calendar_appearance_update(draft, &view)? else {
        return Ok(None);
    };
    let request = update.request;
    match coordinator.set_appearance(update) {
        Ok(()) => Ok(Some(request)),
        Err(rejected) => Err(format!(
            "Не удалось запросить сохранение оформления: {}",
            crate::calendar_dialog::rejection_text(rejected)
        )),
    }
}

/// The receipt of exactly this request id, or None while it has not arrived.
/// A receipt with another id is never ours and never confirms ours.
fn appearance_receipt_result(view: &CalendarView, request: u64) -> Option<Result<(), String>> {
    view.appearance_receipt
        .as_ref()
        .filter(|receipt| receipt.request == request)
        .map(|receipt| receipt.outcome.clone())
}

/// Poll the current immutable view for the receipt of our exact appearance
/// request. Some(Err) is a refusal (vault, stale Google session, ...) that the
/// dialog shows as an error; it is never a success.
pub(crate) fn rings_calendar_apply_receipt(request: u64) -> Option<Result<(), String>> {
    with_state_mut(|state| {
        let view = state.calendar_view()?;
        appearance_receipt_result(&view, request)
    })
    .flatten()
}

/// Save the local list through the existing path only when it differs from the
/// saved one. Returns whether a write was made; no extra write for no change.
pub(crate) fn commit_rings_if_changed(owner: HWND, draft: &ScheduleList) -> Result<bool, String> {
    let changed = with_state_mut(|state| state.saved != *draft)
        .ok_or_else(|| "window state is unavailable".to_owned())?;
    if changed {
        commit_rings(owner, draft)?;
    }
    Ok(changed)
}

/// Persist the dialog's unified ring order after Apply. The tokens are opaque
/// stable identities; only a confirmed write changes ShellState.ring_order.
pub(crate) fn commit_ring_order_if_changed(order: &[String]) -> Result<bool, String> {
    if !with_state_mut(|state| !state.demo_enabled).unwrap_or(false) {
        return Err("В режиме --demo порядок колец недоступен".to_owned());
    }
    let (same, storage) = with_state_mut(|state| (state.ring_order == order, state.storage.clone()))
        .ok_or_else(|| "window state is unavailable".to_owned())?;
    if same {
        return Ok(false);
    }
    let storage = storage.ok_or_else(|| "window state is unavailable".to_owned())?;
    storage.save_ring_order(order).map_err(|error| error.to_string())?;
    let installed = with_state_mut(|state| {
        state.ring_order = order.to_vec();
        state.preview_ring_order = None;
    });
    if installed.is_none() {
        return Err("window state disappeared while saving the ring order".to_owned());
    }
    Ok(true)
}

/// Compute per-index warnings for the saved list at the current local week and
/// Windows zone. Returns the warnings and whether a zone lookup failed.
fn current_calendar_warnings(state: &ShellState) -> (Vec<String>, bool) {
    let now = state.source.sample().local;
    let Some(monday) = local_monday_of(&now) else {
        return (vec![String::new(); state.saved.rings.len()], false);
    };
    let zone = SystemLocalOffset::current();
    let warnings = calendar_warnings(&state.saved, monday, &zone);
    (warnings, zone.take_failure())
}

/// Right-click "Расписания…": run the modal editor over a clone of the saved
/// list. Whatever path the dialog took, the preview is dropped and the saved
/// set is shown again before returning to the message loop.
fn open_schedules_dialog(hwnd: HWND) {
    let Some((list, warnings)) = with_state_mut(|state| {
        if state.demo_enabled {
            return None;
        }
        let (warnings, zone_failed) = current_calendar_warnings(state);
        state.note_zone_failure(zone_failed);
        Some((state.saved.clone(), warnings))
    })
    .flatten()
    else {
        return;
    };
    // The modeless «Календари» window owns its own appearance draft. It must
    // not stay open (and keep a second, independent draft) while the modal
    // schedule editor edits the same styles: close it through its own path
    // (WM_NCDESTROY drops its preview), then drop any leftover shell draft and
    // redraw the saved view before opening the modal dialog.
    calendar_dialog::close();
    drop_calendar_appearance_preview();
    do_refresh(hwnd);

    let calendar_view = with_state_mut(|state| state.calendar_view()).flatten();
    let ring_order = with_state_mut(|state| state.ring_order.clone()).unwrap_or_default();
    let outcome = rings_dialog::show(hwnd, list, warnings, calendar_view, ring_order);
    // Applied, cancelled, closed or failed dialog: the saved list and saved
    // calendar view are the only truth now. Both preview drafts are dropped.
    let _ = with_state_mut(|state| state.cancel_preview());
    drop_calendar_appearance_preview();
    do_refresh(hwnd);
    if let Err(error) = outcome {
        report_error(&format!("Не удалось открыть окно расписаний: {error}"));
    }
}

/// WM_CALENDAR_VIEW_CHANGED. WPARAM is a scalar version hint; the
/// authoritative state is the immutable view. At most one message is posted at
/// a time and a newer notification is coalesced into the gate. The version
/// returned by acknowledge is the *handled* version: even a failed refresh
/// advances it, so the same failed version is never re-posted in a loop; only
/// a strictly newer announcement is posted again.
fn on_calendar_view_message(hwnd: HWND) {
    let announced = with_state_mut(|state| {
        if state.fatal {
            return None;
        }
        state
            .calendar
            .as_ref()
            .map(|calendar| calendar.acknowledge_notification())
    })
    .flatten();
    let Some(announced) = announced else {
        return;
    };
    let due = with_state_mut(|state| state.calendar_view_due()).unwrap_or(false);
    if due {
        do_refresh(hwnd);
    }
    // Handled is not published: an attempt that failed (or ended with the
    // window hidden) still handled this announcement. Do not re-post the same
    // version in a loop; finish_notification only posts a genuinely newer
    // version that arrived while the attempt was running.
    let handled = with_state_mut(|state| {
        state.calendar_handled_version = state
            .calendar_handled_version
            .max(announced)
            .max(state.calendar_applied_version());
        state.calendar_handled_version
    })
    .unwrap_or(0);
    with_state_mut(|state| {
        if let Some(calendar) = &state.calendar {
            calendar.finish_notification(handled);
        }
    });
    // T-008: the single account dialog reads the same immutable view. This is
    // a pointer-free notification; all state borrows above are already closed.
    calendar_dialog::notify_view_changed();
}

fn on_paint(hwnd: HWND) {
    unsafe {
        let mut paint: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut paint);
        if !hdc.is_null() {
            EndPaint(hwnd, &paint);
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER => {
            on_timer(hwnd, wparam);
            0
        }
        WM_POWERBROADCAST => {
            if let Some(result) = resume_result_code(wparam) {
                with_state_mut(|state| {
                    state.invalidate_calendar_zone();
                    state.calendar_wake();
                    state.calendar_tick();
                });
                do_refresh(hwnd);
                result
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_TIMECHANGE | WM_SETTINGCHANGE => {
            if is_clock_refresh_message(msg, wparam) {
                // The zone is re-verified by the refresh; wake invalidates
                // outstanding answers even when the zone version is unchanged.
                with_state_mut(|state| {
                    state.invalidate_calendar_zone();
                    state.calendar_wake();
                    state.calendar_tick();
                });
                do_refresh(hwnd);
            }
            0
        }
        WM_DISPLAYCHANGE => {
            do_refresh(hwnd);
            0
        }
        WM_DPICHANGED => {
            // handle_dpi_changed stages, presents and adopts the new-DPI frame
            // itself. A DPI change whose larger frame cannot be built leaves the
            // working frame and DPI renderer in place instead of exiting.
            match handle_dpi_changed(hwnd, wparam, lparam) {
                Ok(()) => do_refresh(hwnd),
                Err(error) => {
                    eprintln!("w-clock: DPICHANGED не применён: {error}");
                    calendar_surface_failure(hwnd);
                }
            }
            0
        }
        WM_DWMSENDICONICTHUMBNAIL => {
            on_dwm_thumbnail(hwnd, lparam);
            taskbar_hover_from_dwm();
            0
        }
        WM_DWMSENDICONICLIVEPREVIEWBITMAP => {
            on_dwm_live_preview(hwnd);
            0
        }
        WM_SIZE => {
            on_size(hwnd, wparam);
            0
        }
        WM_KEYDOWN if wparam == VK_ESCAPE as usize => {
            // Esc with window focus closes the pinned card. Without a pin the
            // message keeps its previous default handling.
            if with_state_mut(|state| state.calendar_tooltip_pinned).unwrap_or(false) {
                hide_calendar_tooltip(hwnd);
                0
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_KILLFOCUS => {
            // Losing window focus closes only a pinned card; the ordinary
            // hover tooltip keeps its old pointer-driven lifetime.
            if with_state_mut(|state| state.calendar_tooltip_pinned).unwrap_or(false) {
                hide_calendar_tooltip(hwnd);
            }
            0
        }
        WM_MOUSEWHEEL => {
            handle_wheel(hwnd, wparam);
            0
        }
        WM_MOUSEMOVE => {
            // Track leave so a tooltip closes promptly when the pointer leaves
            // the clock without entering the tooltip window. A move over a
            // calendar band shows/updates from the same displayed frame.
            let mut tracking = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            unsafe { TrackMouseEvent(&mut tracking) };
            refresh_calendar_tooltip(hwnd, false);
            0
        }
        WM_MOUSELEAVE => {
            // Leaving onto the tooltip list is not a dismissal: the poll
            // timer and the wheel path keep the anchored list alive. A pinned
            // card (left click) must survive any pointer leave.
            let pinned = with_state_mut(|state| state.calendar_tooltip_pinned).unwrap_or(false);
            let inside_tooltip = cursor_screen_point().is_some_and(calendar_tooltip_point_inside);
            if tooltip_mouseleave_hides(pinned, inside_tooltip) {
                hide_calendar_tooltip(hwnd);
            }
            0
        }
        WM_SHOWWINDOW => {
            if wparam == 0 {
                hide_calendar_tooltip(hwnd);
                0
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_CALENDAR_TOOLTIP_WHEEL => {
            calendar_tooltip_wheel(hwnd, wparam as i32);
            0
        }
        WM_LBUTTONDOWN => {
            // Physical client coordinates of THIS click (never the current
            // cursor and never the keyboard selection): the same displayed
            // layout/projection decides whether an active segment was hit.
            let x = (lparam & 0xffff) as u16 as i16 as i32;
            let y = ((lparam >> 16) & 0xffff) as u16 as i16 as i32;
            if pin_calendar_tooltip_at(hwnd, x, y) {
                // A calendar event is under the click: the existing tooltip
                // shows it and is pinned; the window must not be dragged.
                return 0;
            }
            // No calendar event at this point: the old hide + drag path.
            // The window is layered and alpha-hit-tested: only its visible area
            // receives this message. Release the state borrow before the modal
            // drag loop (SendMessage re-enters this WndProc).
            hide_calendar_tooltip(hwnd);
            ReleaseCapture();
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as WPARAM, 0);
            0
        }
        WM_RBUTTONUP => {
            hide_calendar_tooltip(hwnd);
            show_context_menu(hwnd);
            0
        }
        WM_PAINT => {
            on_paint(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_CLOSE => {
            // Stop delivery synchronously before the window goes away.
            hide_calendar_tooltip(hwnd);
            with_state_mut(|state| state.close_calendar());
            DestroyWindow(hwnd);
            0
        }
        WM_CALENDAR_VIEW_CHANGED => {
            on_calendar_view_message(hwnd);
            0
        }
        WM_DESTROY => {
            on_destroy(hwnd);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn run_message_loop(hinstance: HINSTANCE, dpi: u32, diameter: f32) -> Result<i32, String> {
    let class_name = wide("WClockPaperWindow");
    let window_title = wide("W-Clock — Бумага");
    let cursor = unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) };
    let big_icon = make_clock_icon(32);
    let small_icon = make_clock_icon(16);
    let big_handle = big_icon.as_ref().map_or(std::ptr::null_mut(), |icon| icon.0);
    let small_handle = small_icon.as_ref().map_or(big_handle, |icon| icon.0);
    let window_class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: big_handle,
        hCursor: cursor,
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: small_handle,
    };
    let atom = unsafe { RegisterClassExW(&window_class) };
    if atom == 0 {
        let error = unsafe { GetLastError() };
        if error != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!("RegisterClassExW failed (GetLastError={error})"));
        }
    }

    let side = paper::physical_side_px(diameter, dpi);
    let side = i32::try_from(side).map_err(|_| "initial diameter is too large".to_owned())?;
    if side <= 0 {
        return Err("initial physical diameter is zero".to_owned());
    }
    let screen_width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let screen_height = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let x = ((screen_width - side) / 2).max(0);
    let y = ((screen_height - side) / 2).max(0);

    let ex_style = SHELL_WINDOW_EX_STYLE;
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class_name.as_ptr(),
            window_title.as_ptr(),
            SHELL_WINDOW_STYLE,
            x,
            y,
            side,
            side,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        return Err(format!(
            "CreateWindowExW failed (GetLastError={})",
            unsafe { GetLastError() }
        ));
    }
    if !big_handle.is_null() {
        unsafe { SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, big_handle as LPARAM) };
    }
    if !small_handle.is_null() {
        unsafe { SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, small_handle as LPARAM) };
    }
    enable_iconic_representation(hwnd);
    // Attach the window handle to the calendar bridge: notifications that
    // arrived before this point were remembered in the gate and are posted now.
    with_state_mut(|state| {
        if let Some(calendar) = &state.calendar {
            calendar.attach(hwnd);
        }
    });
    let hover = match create_hover_window(hinstance) {
        Ok(hover) => hover,
        Err(error) => {
            eprintln!("w-clock: hover preview window unavailable: {error}");
            std::ptr::null_mut()
        }
    };
    if !hover.is_null() {
        with_state_mut(|state| state.hover_hwnd = hover);
    }

    // The actual window DPI may differ from GetDpiForSystem on a multi-monitor
    // setup; adopt it for the Renderer before the first frame (refresh_once
    // then presents the ring-aware frame around the old window centre).
    let actual_dpi = unsafe { GetDpiForWindow(hwnd) };
    if actual_dpi != 0 && actual_dpi != dpi {
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
            if let Err(error) = apply_new_dpi(hwnd, actual_dpi, rect.left, rect.top) {
                with_state_mut(|state| state.close_calendar());
                unsafe { DestroyWindow(hwnd) };
                return Err(error);
            }
        }
    }

    if let Err(error) = refresh_once(hwnd) {
        fail_window(hwnd, &error);
    }
    if !matches!(with_state_mut(|state| state.fatal), Some(true)) {
        unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        if unsafe { SetTimer(hwnd, TIMER_WATCHDOG, WATCHDOG_INTERVAL_MS, None) } == 0 {
            fail_window(hwnd, "SetTimer(watchdog) failed");
        }
        if with_state_mut(|state| !state.hover_hwnd.is_null()).unwrap_or(false) {
            let _ = unsafe { SetTimer(hwnd, TIMER_HOVER, HOVER_POLL_MS, None) };
        }
    }

    let mut message: MSG = unsafe { std::mem::zeroed() };
    loop {
        let got = unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) };
        if got == 0 {
            break;
        }
        if got == -1 {
            return Err(format!(
                "GetMessageW failed (GetLastError={})",
                unsafe { GetLastError() }
            ));
        }
        // T-008: let the modeless calendar dialog handle Tab/arrow/Enter/Esc.
        // IsDialogMessageW returns false for messages of the clock window.
        if !calendar_dialog::is_dialog_message(&mut message) {
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    Ok(message.wParam as i32)
}

/// Startup schedule state. --demo is fully isolated: no storage path is
/// resolved, no user file is read and no storage handle exists for a later save.
fn load_initial_schedules(
    demo_enabled: bool,
) -> Result<(ScheduleList, Option<Storage>, Option<String>), String> {
    if demo_enabled {
        return Ok((ScheduleList::new(), None, None));
    }
    let storage = Storage::for_user()
        .map_err(|error| format!("cannot locate the schedule storage: {error}"))?;
    let loaded = storage
        .load()
        .map_err(|error| format!("cannot load the saved schedule list: {error}"))?;
    let warning = loaded.warning.map(|warning| warning.message);
    Ok((loaded.list, Some(storage), warning))
}

/// Startup week-arc setting. --demo never resolves or reads the user's
/// storage; the original dial keeps the enabled default. A read error is a
/// warning only: the loaded schedules stay in place and the enabled default
/// is shown.
fn load_initial_week_arc(
    demo_enabled: bool,
    storage: Option<&Storage>,
) -> (bool, Option<String>) {
    if demo_enabled {
        return (true, None);
    }
    let Some(storage) = storage else {
        return (true, None);
    };
    match storage.load_week_arc() {
        Ok(show_week_arc) => (show_week_arc, None),
        Err(error) => (
            true,
            Some(format!(
                "Не удалось прочитать настройку «Красная дуга недели»: {error}. Показана дуга по умолчанию; расписания не изменены."
            )),
        ),
    }
}

/// The calendar bridge for a newly started window. --demo returns None
/// without resolving any vault path, building a transport or starting a
/// coordinator worker. The ordinary window starts all of that asynchronously;
/// the UI only gets a handle.
fn start_calendar_bridge(demo_enabled: bool) -> Option<CalendarWindow> {
    if demo_enabled {
        None
    } else {
        Some(CalendarWindow::spawn_for_user())
    }
}

/// T-008: the dialog's read-only source. The coordinator handle is cloned and
/// all borrows end before this returns. No coordinator means startup: the
/// dialog shows its error or "запускаются…". The zone failure reason explains
/// why calendar rings are hidden while the schedule rings stay intact.
pub(crate) fn calendar_dialog_source() -> calendar_dialog::DialogSource {
    WINDOW_STATE.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return calendar_dialog::DialogSource::default();
        };
        let Some(state) = guard.as_ref() else {
            return calendar_dialog::DialogSource::default();
        };
        let Some(calendar) = state.calendar.as_ref() else {
            return calendar_dialog::DialogSource::default();
        };
        let zone_reason = match state.calendar_zone_state.as_ref() {
            Some(Err(error)) => Some(error.reason().to_owned()),
            _ => None,
        };
        calendar_dialog::DialogSource {
            coordinator: calendar.coordinator(),
            startup_error: calendar.startup_error(),
            zone_reason,
        }
    })
}

fn run_window(launch: LaunchOptions) -> Result<i32, String> {
    // Call before any DPI query or window creation so coordinates stay physical.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
    if hinstance.is_null() {
        return Err("GetModuleHandleW failed".to_owned());
    }
    let system_dpi = unsafe { GetDpiForSystem() };
    let dpi = if system_dpi == 0 { 96 } else { system_dpi };
    #[cfg(debug_assertions)]
    let requested_diameter = launch
        .debug
        .diameter_logical_px
        .unwrap_or(DEFAULT_DIAMETER_LOGICAL_PX);
    #[cfg(not(debug_assertions))]
    let requested_diameter = DEFAULT_DIAMETER_LOGICAL_PX;
    let diameter = clamp_diameter_logical_px(requested_diameter);
    let font_bytes = load_font_bytes()?;
    let renderer = paper::Renderer::new(font_bytes.clone(), dpi)
        .map_err(|error| format!("cannot create the Paper renderer: {error}"))?;
    #[cfg(debug_assertions)]
    let source: Box<dyn TimeSource> = match launch.debug.at {
        Some(at) => Box::new(FixedTimeSource { now: at }),
        None => Box::new(SystemTimeSource),
    };
    #[cfg(not(debug_assertions))]
    let source: Box<dyn TimeSource> = Box::new(SystemTimeSource);
    let (saved, storage, load_warning) = load_initial_schedules(launch.options.demo)?;
    let (show_week_arc, week_arc_warning) =
        load_initial_week_arc(launch.options.demo, storage.as_ref());
    let ring_order = if launch.options.demo {
        Vec::new()
    } else {
        storage
            .as_ref()
            .and_then(|storage| storage.load_ring_order().ok())
            .unwrap_or_default()
    };
    let calendar = start_calendar_bridge(launch.options.demo);
    let state = ShellState {
        source,
        demo_enabled: launch.options.demo,
        diameter_logical_px: diameter,
        dpi,
        font_bytes,
        renderer,
        saved,
        preview: None,
        show_week_arc,
        storage,
        local: None,
        delay: None,
        utc_minute: None,
        zone_warning_active: false,
        warnings: Vec::new(),
        calendar_appearance_draft: None,
        ring_order,
        preview_ring_order: None,
        calendar_zone: CalendarZoneCache::new(),
        calendar_zone_state: None,
        calendar,
        #[cfg(test)]
        calendar_view_override: None,
        calendar_hidden: false,
        surface_has_calendar: false,
        calendar_handled_version: 0,
        frame: None,
        minimized: false,
        hover_hwnd: std::ptr::null_mut(),
        hover_visible: false,
        hover_dpi: 0,
        hover_point: None,
        hover_ticks: 0,
        hover_checked: false,
        hover_match: false,
        hover_suppressed: false,
        hover_foreign: false,
        hover_invalidated: false,
        calendar_tooltip_hwnd: std::ptr::null_mut(),
        calendar_tooltip_visible: false,
        calendar_tooltip_content: None,
        calendar_tooltip_anchor: None,
        calendar_tooltip_second: None,
        calendar_tooltip_scroll: 0,
        calendar_tooltip_position: None,
        calendar_tooltip_timer: false,
        calendar_tooltip_pinned: false,
        fatal: false,
        exit_code: 0,
    };
    WINDOW_STATE.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });
    if let Some(message) = load_warning {
        report_warning(&message);
    }
    if let Some(message) = week_arc_warning {
        report_warning(&message);
    }
    // Needed by MSAA AccessibleObjectFromPoint on the hover-check path.
    let com_result = unsafe { CoInitializeEx(std::ptr::null(), 0x2) };
    let outcome = run_message_loop(hinstance, dpi, diameter);
    WINDOW_STATE.with(|cell| {
        let _ = cell.borrow_mut().take();
    });
    if com_result >= 0 {
        unsafe { CoUninitialize() };
    }
    outcome
}

fn main() {
    let mut args = Vec::new();
    for argument in std::env::args_os().skip(1) {
        match argument.into_string() {
            Ok(text) => args.push(text),
            Err(_) => {
                report_error(&format!("argument is not valid Unicode\n{USAGE}"));
                std::process::exit(2);
            }
        }
    }
    let launch = match parse_launch_args(&args) {
        Ok(launch) => launch,
        Err(error) => {
            report_error(&format!("{error}\n{USAGE}"));
            std::process::exit(2);
        }
    };
    match run_window(launch) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            report_error(&error);
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use w_clock::schedule::Schedule;

    pub(crate) fn local(
        year: i32,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
        millisecond: u16,
    ) -> LocalDateTime {
        LocalDateTime {
            year,
            month,
            day,
            hour,
            minute,
            second,
            millisecond,
        }
    }

    struct CountingSource {
        inner: TestTimeSource,
        reads: std::cell::Cell<u32>,
    }

    impl CountingSource {
        fn new(now: LocalDateTime) -> Self {
            Self {
                inner: TestTimeSource::new(now),
                reads: std::cell::Cell::new(0),
            }
        }

        fn set(&self, now: LocalDateTime) {
            self.inner.set(now);
        }

        fn reads(&self) -> u32 {
            self.reads.get()
        }
    }

    impl TimeSource for CountingSource {
        fn sample(&self) -> TimeSample {
            self.reads.set(self.reads.get() + 1);
            self.inner.sample()
        }
    }

    #[test]
    fn parse_args_without_demo_keeps_the_demo_mode_off() {
        let options = parse_args(Vec::<&str>::new()).unwrap();
        assert!(!options.demo);
        assert_eq!(options, Options::default());
    }

    #[test]
    fn parse_args_demo_flag_enables_the_demo_mode() {
        assert_eq!(parse_args(["--demo"]).unwrap(), Options { demo: true });
        assert_eq!(parse_args(["--demo", "--demo"]).unwrap(), Options { demo: true });
    }

    #[test]
    fn parse_args_rejects_anything_but_demo() {
        assert!(parse_args(["--at", "2026-12-25T16:00"]).is_err());
        assert!(parse_args(["--demo=1"]).is_err());
        assert!(parse_args(["--unknown"]).is_err());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn parse_launch_args_accepts_debug_time_and_size_controls() {
        let launch = parse_launch_args([
            "--demo",
            "--at",
            "2026-12-25T16:00",
            "--size",
            "400",
        ])
        .unwrap();
        assert!(launch.options.demo);
        assert_eq!(launch.debug.at, Some(local(2026, 12, 25, 16, 0, 0, 0)));
        assert_eq!(launch.debug.diameter_logical_px, Some(400.0));
    }

    #[test]
    fn parse_launch_args_without_demo_keeps_the_live_mode_on() {
        let launch = parse_launch_args(Vec::<&str>::new()).unwrap();
        assert!(!launch.options.demo);
        #[cfg(debug_assertions)]
        {
            assert_eq!(launch.debug.at, None);
            assert_eq!(launch.debug.diameter_logical_px, None);
        }
        assert!(parse_launch_args(["--size", "0"]).is_err());
        assert!(parse_launch_args(["--size", "NaN"]).is_err());
        assert!(parse_launch_args(["--capture"]).is_err());
    }

    #[cfg(not(debug_assertions))]
    #[test]
    fn release_build_rejects_debug_only_flags() {
        assert!(parse_launch_args(["--at", "2026-12-25T16:00"]).is_err());
        assert!(parse_launch_args(["--size", "400"]).is_err());
    }

    #[test]
    fn parse_at_accepts_seconds_fractions_and_a_space_separator() {
        assert_eq!(
            parse_local_datetime("2026-12-25 16:00:05.5").unwrap(),
            local(2026, 12, 25, 16, 0, 5, 500)
        );
        assert_eq!(
            parse_local_datetime("2026-12-25T16:00:05.05").unwrap(),
            local(2026, 12, 25, 16, 0, 5, 50)
        );
        assert!(parse_local_datetime("2026-02-30T16:00").is_err());
        assert!(parse_local_datetime("2026-12-25T24:00").is_err());
        assert!(parse_local_datetime("16:00").is_err());
        assert!(parse_local_datetime("2026-12-25T16:00Z").is_err());
    }

    #[test]
    fn minute_transition_rereads_the_source_and_recomputes_the_delay() {
        let source = CountingSource::new(local(2026, 12, 25, 16, 0, 30, 500));
        let first = refresh_clock(&source, true).unwrap();
        assert_eq!(first.local.minute, 0);
        assert_eq!(first.delay, Duration::from_millis(29_500));
        assert_eq!(source.reads(), 1);

        source.set(local(2026, 12, 25, 16, 1, 0, 0));
        let second = refresh_clock(&source, true).unwrap();
        assert_eq!(second.local.hour, 16);
        assert_eq!(second.local.minute, 1);
        assert_eq!(second.delay, Duration::from_millis(60_000));
        assert_eq!(source.reads(), 2);
        assert_ne!(second.snapshot, first.snapshot);
    }

    #[test]
    fn late_timer_after_sleep_uses_fresh_local_time_not_accumulated_minutes() {
        let source = TestTimeSource::new(local(2026, 12, 25, 16, 0, 30, 500));
        let scheduled = refresh_clock(&source, true).unwrap();
        assert_eq!(scheduled.delay, Duration::from_millis(29_500));

        // The computer slept; the previous timer fires only after waking up here.
        source.set(local(2026, 12, 25, 16, 3, 45, 250));
        let late = refresh_clock(&source, true).unwrap();
        assert_eq!(late.local.hour, 16);
        assert_eq!(late.local.minute, 3);
        assert_eq!(late.local.second, 45);
        assert_eq!(late.delay, Duration::from_millis(14_750));
        assert_ne!(late.delay, scheduled.delay);
        assert_ne!(late.snapshot, scheduled.snapshot);
    }

    #[test]
    fn resume_and_time_change_are_clock_refresh_messages() {
        assert!(is_clock_refresh_message(WM_TIMECHANGE, 0));
        assert!(is_clock_refresh_message(
            WM_POWERBROADCAST,
            PBT_APMRESUMEAUTOMATIC as WPARAM
        ));
        assert!(is_clock_refresh_message(
            WM_POWERBROADCAST,
            PBT_APMRESUMESUSPEND as WPARAM
        ));
        assert!(is_clock_refresh_message(WM_SETTINGCHANGE, 0));
        assert!(!is_clock_refresh_message(WM_POWERBROADCAST, 0));
        assert!(!is_clock_refresh_message(WM_TIMER, TIMER_WATCHDOG));
    }

    #[test]
    fn both_handled_resume_power_messages_return_true() {
        assert_eq!(resume_result_code(PBT_APMRESUMEAUTOMATIC as WPARAM), Some(1));
        assert_eq!(resume_result_code(PBT_APMRESUMESUSPEND as WPARAM), Some(1));
        assert_eq!(resume_result_code(0), None);
    }

    #[test]
    fn resume_and_time_change_paths_read_the_source_and_replan_from_fresh_time() {
        let source = CountingSource::new(local(2026, 12, 25, 16, 0, 30, 500));
        let before_resume = refresh_clock(&source, true).unwrap();
        assert_eq!(before_resume.delay, Duration::from_millis(29_500));

        source.set(local(2026, 12, 26, 9, 15, 10, 0));
        assert!(is_clock_refresh_message(
            WM_POWERBROADCAST,
            PBT_APMRESUMEAUTOMATIC as WPARAM
        ));
        let after_resume = refresh_clock(&source, true).unwrap();
        assert_eq!(after_resume.local.day, 26);
        assert_eq!(after_resume.local.hour, 9);
        assert_eq!(after_resume.local.minute, 15);
        assert_eq!(after_resume.delay, Duration::from_millis(50_000));

        source.set(local(2026, 12, 26, 9, 16, 50, 0));
        assert!(is_clock_refresh_message(WM_TIMECHANGE, 0));
        let after_time_change = refresh_clock(&source, true).unwrap();
        assert_eq!(after_time_change.local.minute, 16);
        assert_eq!(after_time_change.delay, Duration::from_millis(10_000));
        assert_eq!(source.reads(), 3);
    }

    #[test]
    fn one_utc_sample_carries_local_time_offset_and_utc_minute() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let source = UtcSource { local: local_time, utc };
        let sample = source.sample();
        assert_eq!(sample.local, local_time);
        assert_eq!(sample.utc_minute, utc);
        assert_eq!(sample.offset_minutes, 180);
        assert_eq!(
            offset_minutes_from_local(&sample.local, sample.utc_minute),
            Some(sample.offset_minutes)
        );
        let refreshed = refresh_clock(&source, false).unwrap();
        assert_eq!(refreshed.local, local_time);
        assert_eq!(refreshed.utc_minute, utc);
        assert_eq!(refreshed.offset_minutes, 180);
    }

    #[test]
    fn sample_from_utc_systemtime_converts_that_same_instant_to_local_fields() {
        let utc = SYSTEMTIME {
            wYear: 2026,
            wMonth: 12,
            wDay: 25,
            wDayOfWeek: 0,
            wHour: 10,
            wMinute: 30,
            wSecond: 45,
            wMilliseconds: 678,
        };
        let sample = sample_from_utc_systemtime(&utc);
        assert_eq!(sample.utc_minute, schedule_utc_minute(2026, 12, 25, 10, 30));
        assert_eq!(sample.local.second, 45);
        assert_eq!(sample.local.millisecond, 678);
        let mut expected_local = SYSTEMTIME::default();
        let ok = unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut expected_local) };
        assert_ne!(ok, 0);
        assert_eq!(sample.local, local_fields(&expected_local));
        assert_eq!(
            sample.offset_minutes,
            offset_minutes_from_local(&sample.local, sample.utc_minute).unwrap()
        );
    }

    struct FailingZoneProbe;

    impl WindowsTimeZoneProbe for FailingZoneProbe {
        fn key(&self) -> Result<crate::calendar_sync::zone::WindowsZoneKey, ZoneUnavailable> {
            Err(ZoneUnavailable::new(
                crate::calendar_sync::zone::ZoneUnavailableKind::WindowsZoneUnmapped,
                "тест: зона не сопоставлена",
            ))
        }

        fn offset_minutes_at(&self, _utc_minute: i64) -> Option<i32> {
            None
        }
    }

    #[test]
    fn a_failed_calendar_zone_hides_only_the_calendar_projection() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        let hidden = prepare_view_with(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &FailingZoneProbe,
            None,
        )
        .unwrap();
        let refused = hidden
            .calendar_zone
            .as_ref()
            .err()
            .expect("calendar projection hidden");
        assert_eq!(
            refused.kind(),
            crate::calendar_sync::zone::ZoneUnavailableKind::WindowsZoneUnmapped
        );
        // The starter list has one thickness-4 ring: 640 + 2 * 4 = 648.
        assert_eq!(hidden.presentation.width, 648);
        assert_eq!(hidden.presentation.height, 648);
        assert_eq!(hidden.warnings.len(), state.saved.rings.len());
        assert_eq!(hidden.local, local_time);
        assert_eq!(hidden.utc_minute, utc);
        assert!(!hidden.presentation.bgra.is_empty());
    }

    #[test]
    fn wheel_zoom_is_clamped_to_the_paper_minimum_and_a_safe_maximum() {
        assert_eq!(clamp_diameter_logical_px(400.0), 400.0);
        assert_eq!(clamp_diameter_logical_px(399.0), 400.0);
        assert_eq!(clamp_diameter_logical_px(f32::NAN), 400.0);
        assert_eq!(clamp_diameter_logical_px(f32::INFINITY), 400.0);
        assert!(zoom_diameter_logical_px(400.0, 120) > 400.0);
        assert_eq!(zoom_diameter_logical_px(400.0, -120), 400.0);
        assert_eq!(zoom_diameter_logical_px(600.0, -100_000), 400.0);
        assert_eq!(
            zoom_diameter_logical_px(600.0, 100_000),
            MAX_DIAMETER_LOGICAL_PX
        );
        assert_eq!(zoom_diameter_logical_px(600.0, 0), 600.0);
    }

    #[test]
    fn watchdog_ignores_seconds_inside_a_minute_and_notices_a_new_minute() {
        let start = local(2026, 12, 25, 16, 0, 1, 0);
        let same_minute = local(2026, 12, 25, 16, 0, 59, 999);
        let next_minute = local(2026, 12, 25, 16, 1, 0, 0);
        assert_eq!(visible_local_key(&start), visible_local_key(&same_minute));
        assert_ne!(visible_local_key(&start), visible_local_key(&next_minute));
        assert_eq!(visible_local_key(&start), (2026, 12, 25, 16, 0));
    }

    #[test]
    fn delay_to_next_minute_is_positive_even_at_the_last_millisecond() {
        assert_eq!(
            delay_to_next_minute(&local(2026, 12, 25, 23, 59, 59, 999)),
            Duration::from_millis(1)
        );
        assert_eq!(
            delay_to_next_minute(&local(2026, 12, 25, 0, 0, 0, 0)),
            Duration::from_millis(60_000)
        );
    }

    #[test]
    fn overlay_conversion_swaps_red_and_blue_only_in_place() {
        let mut pixel = [1_u8, 2, 3, 4];
        premultiplied_rgba_to_bgra(&mut pixel);
        assert_eq!(pixel, [3, 2, 1, 4]);
    }

    #[test]
    fn thumbnail_lparam_uses_high_word_as_width_and_low_word_as_height() {
        let packed = ((160_u32) << 16) | 120;
        assert_eq!(thumbnail_max_size(packed as LPARAM), (160, 120));
        assert_eq!(thumbnail_side(160, 120), 120);
        assert_eq!(thumbnail_side(120, 160), 120);
        assert_eq!(thumbnail_side(160, 160), 160);
        let side = thumbnail_side(160, 120);
        assert!(side <= 160 && side <= 120);
    }

    #[test]
    fn box_scale_averages_quadrants_and_keeps_premultiplied_channels() {
        let quadrants: [[u8; 4]; 4] = [
            [10, 20, 30, 200],
            [40, 50, 60, 220],
            [70, 80, 90, 240],
            [100, 110, 120, 255],
        ];
        let mut src = vec![0_u8; 4 * 4 * 4];
        for y in 0..4usize {
            for x in 0..4usize {
                let quadrant = (x / 2) + 2 * (y / 2);
                let index = (y * 4 + x) * 4;
                src[index..index + 4].copy_from_slice(&quadrants[quadrant]);
            }
        }
        let dst = scale_bgra_box(&src, 4, 4, 2, 2).unwrap();
        assert_eq!(dst.len(), 2 * 2 * 4);
        assert_eq!(&dst[0..4], &quadrants[0]);
        assert_eq!(&dst[4..8], &quadrants[1]);
        assert_eq!(&dst[8..12], &quadrants[2]);
        assert_eq!(&dst[12..16], &quadrants[3]);
        assert!(scale_bgra_box(&src[..15], 4, 4, 2, 2).is_none());
        assert!(scale_bgra_box(&src, 4, 4, 0, 2).is_none());
        assert_eq!(scale_bgra_box(&src, 4, 4, 4, 4).unwrap(), src);
    }

    #[test]
    fn minimize_transition_tracks_taskbar_minimize_and_restore() {
        assert_eq!(
            minimize_transition(false, SIZE_MINIMIZED as WPARAM),
            (true, false)
        );
        assert_eq!(
            minimize_transition(true, SIZE_MINIMIZED as WPARAM),
            (true, false)
        );
        assert_eq!(
            minimize_transition(
                true,
                windows_sys::Win32::UI::WindowsAndMessaging::SIZE_RESTORED as WPARAM
            ),
            (false, true)
        );
        assert_eq!(
            minimize_transition(
                false,
                windows_sys::Win32::UI::WindowsAndMessaging::SIZE_RESTORED as WPARAM
            ),
            (false, false)
        );
    }

    #[test]
    fn taskbar_style_is_appwindow_without_toolwindow_and_stays_borderless() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{WS_CAPTION, WS_EX_TOOLWINDOW, WS_THICKFRAME};
        assert_ne!(SHELL_WINDOW_EX_STYLE & WS_EX_APPWINDOW, 0);
        assert_eq!(SHELL_WINDOW_EX_STYLE & WS_EX_TOOLWINDOW, 0);
        assert_ne!(SHELL_WINDOW_STYLE & WS_POPUP, 0);
        assert_ne!(SHELL_WINDOW_STYLE & WS_MINIMIZEBOX, 0);
        assert_ne!(SHELL_WINDOW_STYLE & WS_SYSMENU, 0);
        assert_eq!(SHELL_WINDOW_STYLE & (WS_CAPTION | WS_THICKFRAME), 0);
    }

    #[test]
    fn clock_icon_pixels_have_transparent_corners_and_a_red_hand() {
        let icon = clock_icon_bgra(32);
        assert_eq!(icon.len(), 32 * 32 * 4);
        assert_eq!(icon[3], 0);
        let center = (16 * 32 + 16) * 4;
        assert!(icon[center + 3] > 0);
        assert!(icon
            .chunks_exact(4)
            .any(|pixel| i32::from(pixel[2]) > i32::from(pixel[0]) + 100));
        assert!(icon
            .chunks_exact(4)
            .any(|pixel| pixel[3] == 255 && pixel[2] < 80));
    }
    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    fn rect_contains_point(r: &RECT, p: POINT) -> bool {
        p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
    }

    #[test]
    fn hover_preview_stays_inside_work_area_on_all_four_taskbar_edges() {
        let monitor = rect(0, 0, 1920, 1080);
        let cases = [
            (rect(0, 0, 1920, 1040), POINT { x: 960, y: 1060 }),
            (rect(0, 40, 1920, 1080), POINT { x: 960, y: 20 }),
            (rect(60, 0, 1920, 1080), POINT { x: 20, y: 540 }),
            (rect(0, 0, 1860, 1080), POINT { x: 1900, y: 540 }),
        ];
        for (work, cursor) in cases {
            let preview = hover_preview_rect(cursor, &monitor, &work, 400);
            assert_eq!(preview.right - preview.left, 400);
            assert_eq!(preview.bottom - preview.top, 400);
            assert!(preview.left >= work.left && preview.top >= work.top);
            assert!(preview.right <= work.right && preview.bottom <= work.bottom);
            assert!(!rect_contains_point(&preview, cursor));
        }
    }

    #[test]
    fn hover_preview_reserves_175_for_the_flyout_and_sits_below_a_top_taskbar() {
        let monitor = rect(0, 0, 1920, 1080);
        let top_taskbar = rect(0, 40, 1920, 1080);
        let top = hover_preview_rect(POINT { x: 960, y: 20 }, &monitor, &top_taskbar, 400);
        assert_eq!(top.top, top_taskbar.top + 175);
        assert_eq!(top.left, 760);
        let bottom_taskbar = rect(0, 0, 1920, 1040);
        let bottom = hover_preview_rect(POINT { x: 960, y: 1060 }, &monitor, &bottom_taskbar, 400);
        assert_eq!(bottom.bottom, bottom_taskbar.bottom - 175);
        let near_button = hover_preview_rect(POINT { x: 1400, y: 20 }, &monitor, &top_taskbar, 400);
        assert_eq!(near_button.left, 1200);
        assert!(near_button.left <= 1400 && 1400 < near_button.right);
    }

    #[test]
    fn hover_preview_never_covers_the_cursor_even_without_a_work_area_gap() {
        let monitor = rect(0, 0, 1920, 1080);
        let cursor = POINT { x: 960, y: 1070 };
        let preview = hover_preview_rect(cursor, &monitor, &monitor, 400);
        assert!(!rect_contains_point(&preview, cursor));
    }

    #[test]
    fn accessible_name_matching_recognises_w_clock_title_variants() {
        assert!(name_identifies_w_clock("W-Clock — Бумага"));
        assert!(name_identifies_w_clock("w-clock"));
        assert!(name_identifies_w_clock("W CLOCK"));
        assert!(name_identifies_w_clock("wclock"));
        assert!(!name_identifies_w_clock("Google Chrome"));
        assert!(!name_identifies_w_clock(""));
    }

    #[test]
    fn only_primary_and_secondary_shell_tray_classes_are_accepted() {
        assert!(is_shell_tray_class("Shell_TrayWnd"));
        assert!(is_shell_tray_class("Shell_SecondaryTrayWnd"));
        assert!(!is_shell_tray_class("Shell_TrayWnd2"));
        assert!(!is_shell_tray_class("Progman"));
    }

    #[test]
    fn hover_preview_style_is_click_through_and_has_no_taskbar_button() {
        assert_ne!(HOVER_WINDOW_EX_STYLE & WS_EX_LAYERED, 0);
        assert_ne!(HOVER_WINDOW_EX_STYLE & WS_EX_TOOLWINDOW, 0);
        assert_ne!(HOVER_WINDOW_EX_STYLE & WS_EX_NOACTIVATE, 0);
        assert_ne!(HOVER_WINDOW_EX_STYLE & WS_EX_TRANSPARENT, 0);
        assert_eq!(HOVER_WINDOW_EX_STYLE & WS_EX_APPWINDOW, 0);
    }

    #[test]
    fn hover_preview_is_400_logical_px_at_every_dpi() {
        assert_eq!(HOVER_LOGICAL_SIDE, 400.0);
        assert_eq!(paper::physical_side_px(HOVER_LOGICAL_SIDE, 96), 400);
        assert_eq!(paper::physical_side_px(HOVER_LOGICAL_SIDE, 144), 600);
        assert_eq!(paper::physical_side_px(HOVER_LOGICAL_SIDE, 192), 800);
    }

    #[test]
    fn geometry_accepts_a_nonstandard_top_taskbar_band_but_not_the_work_area() {
        let monitor = rect(0, 0, 1920, 1080);
        let top_band = rect(0, 40, 1920, 1080);
        assert!(point_in_taskbar_band(POINT { x: 500, y: 20 }, &monitor, &top_band));
        assert!(!point_in_taskbar_band(POINT { x: 500, y: 100 }, &monitor, &top_band));
        assert!(!point_in_taskbar_band(POINT { x: -1, y: 20 }, &monitor, &top_band));
        assert!(point_in_taskbar_band(POINT { x: 500, y: 1070 }, &monitor, &rect(0, 0, 1920, 1040)));
        assert!(!point_in_taskbar_band(POINT { x: 500, y: 20 }, &monitor, &monitor));
    }

    #[test]
    fn dwm_thumbnail_fallback_needs_the_same_tray_point_and_no_foreign_name() {
        let point = POINT { x: 10, y: 20 };
        let other = POINT { x: 11, y: 20 };
        assert!(dwm_fallback_accepts(Some(point), point, false, false));
        assert!(!dwm_fallback_accepts(Some(other), point, false, false));
        assert!(!dwm_fallback_accepts(Some(point), point, true, false));
        assert!(!dwm_fallback_accepts(Some(point), point, false, true));
        assert!(!dwm_fallback_accepts(None, point, false, false));
    }

    #[test]
    fn thumbnail_pixels_is_a_clean_downscale_without_a_centre_overlay() {
        let frame = Presentation { width: 80, height: 80, bgra: vec![0_u8; 80 * 80 * 4] };
        let same = thumbnail_pixels(&frame, 80).unwrap();
        assert_eq!(same.len(), 80 * 80 * 4);
        assert!(same.iter().all(|&byte| byte == 0));
        let reduced = thumbnail_pixels(&frame, 40).unwrap();
        assert_eq!(reduced.len(), 40 * 40 * 4);
        assert!(reduced.iter().all(|&byte| byte == 0));
        assert!(thumbnail_pixels(&frame, 0).is_none());
    }

    // ---- T-005: rings in the window -------------------------------------

    /// Deterministic clock whose genuine UTC minute is supplied explicitly
    /// (the real SystemTimeSource takes it from GetSystemTime instead).
    pub(crate) struct UtcSource {
        pub(crate) local: LocalDateTime,
        pub(crate) utc: i64,
    }

    impl TimeSource for UtcSource {
        fn sample(&self) -> TimeSample {
            TimeSample {
                local: self.local,
                utc_minute: self.utc,
                offset_minutes: offset_minutes_from_local(&self.local, self.utc).unwrap_or(0),
            }
        }
    }

    pub(crate) fn schedule_utc_minute(year: u16, month: u8, day: u8, hour: u8, minute: u8) -> i64 {
        let date = ScheduleDate::new(year, month, day).expect("valid test date");
        i64::from(date.ordinal()) * 1440 + i64::from(hour) * 60 + i64::from(minute)
    }

    pub(crate) fn ring_state(list: ScheduleList, source: UtcSource) -> ShellState {
        let font_bytes = load_font_bytes().expect("a system font");
        let renderer = paper::Renderer::new(font_bytes.clone(), 96).expect("font renderer");
        ShellState {
            source: Box::new(source),
            demo_enabled: false,
            diameter_logical_px: 640.0,
            dpi: 96,
            font_bytes,
            renderer,
            saved: list,
            preview: None,
            show_week_arc: true,
            storage: Some(Storage::in_dir(
                std::env::temp_dir().join("w-clock-test-never-written"),
            )),
            local: None,
            delay: None,
            utc_minute: None,
            zone_warning_active: false,
            warnings: Vec::new(),
            calendar_appearance_draft: None,
            ring_order: Vec::new(),
            preview_ring_order: None,
            calendar_zone: CalendarZoneCache::new(),
            calendar_zone_state: None,
            calendar: None,
            #[cfg(test)]
            calendar_view_override: None,
            calendar_hidden: false,
            surface_has_calendar: false,
            calendar_handled_version: 0,
            frame: None,
            minimized: false,
            hover_hwnd: std::ptr::null_mut(),
            hover_visible: false,
            hover_dpi: 0,
            hover_point: None,
            hover_ticks: 0,
            hover_checked: false,
            hover_match: false,
            hover_suppressed: false,
            hover_foreign: false,
            hover_invalidated: false,
            calendar_tooltip_hwnd: std::ptr::null_mut(),
            calendar_tooltip_visible: false,
            calendar_tooltip_content: None,
            calendar_tooltip_anchor: None,
            calendar_tooltip_second: None,
            calendar_tooltip_scroll: 0,
            calendar_tooltip_position: None,
            calendar_tooltip_timer: false,
            calendar_tooltip_pinned: false,
            fatal: false,
            exit_code: 0,
        }
    }

    pub(crate) fn deepseek_list(count: usize) -> ScheduleList {
        let mut list = ScheduleList::new();
        for index in 0..count {
            let mut schedule = Schedule::deepseek();
            schedule.name = format!("Кольцо {index}");
            list.add(schedule).expect("deepseek validates");
        }
        list
    }

    #[test]
    fn ring_overlay_caption_and_arcs_for_deepseek_25_december_2026_1300_msk_are_63_hours() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let monday = local_monday_of(&local_time).expect("monday");
        let zone = w_clock::schedule::FixedLocalOffset(180);
        let list = ScheduleList::starter();
        let built = build_ring_overlay(&list, monday, utc, &zone).unwrap();
        assert_eq!(built.overlay.rings.len(), 1);
        assert_eq!(built.overlay.rings[0].thickness, 4);
        assert_eq!(
            built.overlay.rings[0].color,
            parse_ring_color(&list.rings[0].color).unwrap()
        );
        assert!(!built.overlay.rings[0].active_ranges.is_empty());
        assert_eq!(built.warnings, vec![String::new()]);
        let caption = built.overlay.caption.as_ref().expect("countdown caption");
        assert_eq!(caption.name, "DeepSeek −50%");
        assert_eq!(caption.state, "До конца: 63 ч 00 мин");
    }

    #[test]
    fn calendar_warnings_are_aligned_with_list_indexes_and_empty_when_covered() {
        let mut list = ScheduleList::new();
        list.add(Schedule::deepseek()).unwrap();
        let mut partial = Schedule::deepseek();
        partial.name = "Только 2026".to_owned();
        partial.calendar.years = vec![2026];
        partial.calendar.holidays.retain(|date| date.year() == 2026);
        partial.calendar.workdays.retain(|date| date.year() == 2026);
        partial.validate().unwrap();
        list.add(partial).unwrap();

        // The week Mon 2026-12-28 .. Sun 2027-01-03 touches 2027.
        let monday = ScheduleDate::new(2026, 12, 28).unwrap();
        let warnings = calendar_warnings(&list, monday, &w_clock::schedule::FixedLocalOffset(180));
        assert_eq!(warnings.len(), list.rings.len());
        assert_eq!(warnings[0], "");
        assert_eq!(
            warnings[1],
            "Год 2027 вне покрытия календаря (покрыты: 2026)."
        );
    }

    #[test]
    fn zero_to_twelve_rings_grows_and_removing_them_returns_to_the_base_dial() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let mut state = ring_state(
            ScheduleList::new(),
            UtcSource { local: local_time, utc },
        );
        let empty = state.prepare_view().unwrap();
        assert_eq!(
            (empty.presentation.width, empty.presentation.height),
            (640, 640)
        );

        let draft = deepseek_list(12);
        let prepared = state
            .prepare_view_for(&draft, state.diameter_logical_px)
            .unwrap();
        state.adopt_preview(&draft, prepared);
        let grown = state.prepare_view().unwrap();
        // 12 visible rings of thickness 4 with the default gap 2: growth is
        // 12 * 4 + 11 * 2 = 70 design units per side, so the 640-unit design
        // frame grows to 640 + 2 * 70 = 780 logical px at base 640.
        assert_eq!(
            (grown.presentation.width, grown.presentation.height),
            (780, 780)
        );
        assert_eq!(state.preview.as_ref().unwrap().len(), 12);
        assert!(state.saved.is_empty());

        // The 780 frame must stay centred on the old 640 frame's centre.
        let before = RECT { left: 100, top: 100, right: 740, bottom: 740 };
        let (x, y) = centered_destination(&before, 780, 780);
        assert_eq!((x, y), (30, 30));
        assert_eq!(x * 2 + 780, before.left + before.right);
        assert_eq!(y * 2 + 780, before.top + before.bottom);

        state.cancel_preview();
        let back = state.prepare_view().unwrap();
        assert_eq!(
            (back.presentation.width, back.presentation.height),
            (640, 640)
        );
        assert!(state.preview.is_none());
        assert!(state.saved.is_empty());
    }

    #[test]
    fn cancel_after_preview_restores_the_saved_frame_and_discards_the_draft() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let mut state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        let baseline = state.prepare_view().unwrap();
        // One starter ring of thickness 4 with the default gap: 640 + 8.
        assert_eq!(baseline.presentation.width, 648);

        let mut draft = state.saved.clone();
        draft.set_color(0, "#123456").unwrap();
        draft.add(Schedule::deepseek()).unwrap();
        let prepared = state
            .prepare_view_for(&draft, state.diameter_logical_px)
            .unwrap();
        state.adopt_preview(&draft, prepared);
        assert!(state.preview.is_some());
        assert_eq!(state.saved, ScheduleList::starter());
        let preview_frame = state.prepare_view().unwrap();
        // Two thickness-4 rings with the default gap 2: 640 + 2 * (4 + 4 + 2).
        assert_eq!(preview_frame.presentation.width, 660);
        assert_ne!(preview_frame.presentation.bgra, baseline.presentation.bgra);

        state.cancel_preview();
        let restored = state.prepare_view().unwrap();
        assert_eq!(restored.presentation.width, baseline.presentation.width);
        assert_eq!(restored.presentation.bgra, baseline.presentation.bgra);
        assert!(state.preview.is_none());
        assert_eq!(state.saved, ScheduleList::starter());
    }

    #[test]
    fn refused_growth_leaves_the_working_frame_and_saved_set_untouched() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let mut state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        let baseline = state.prepare_view().unwrap();
        let baseline_width = baseline.presentation.width;
        state.adopt_view(baseline);
        assert_eq!(state.frame.as_ref().unwrap().width, baseline_width);

        // 500 rings at the maximum wheel diameter exceed the renderer's safe
        // frame limit; preparing that growth must fail without adopting it.
        // (400 rings with the default gap 2 grow to 13590 px, still below it.)
        let huge = deepseek_list(500);
        let refused = state.prepare_view_for(&huge, MAX_DIAMETER_LOGICAL_PX);
        assert!(refused.is_err());
        assert!(state.preview.is_none());
        assert_eq!(state.saved, ScheduleList::starter());
        assert_eq!(state.frame.as_ref().unwrap().width, baseline_width);
        assert_eq!(state.diameter_logical_px, 640.0);
    }

    #[test]
    fn same_local_wall_reading_with_different_real_utc_minute_gives_the_real_countdown() {
        // Two different real UTC minutes that map to the same local wall
        // reading: this is what happens in the repeated DST hour. The caption
        // must follow the genuine UTC minute, not the ambiguous local fields.
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let zone = w_clock::schedule::FixedLocalOffset(180);
        let monday = local_monday_of(&local_time).unwrap();
        let list = ScheduleList::starter();
        let first = refresh_clock(
            &UtcSource { local: local_time, utc },
            false,
        )
        .unwrap();
        let second = refresh_clock(
            &UtcSource { local: local_time, utc: utc + 60 },
            false,
        )
        .unwrap();
        assert_eq!(first.utc_minute, utc);
        assert_eq!(second.utc_minute, utc + 60);
        // The same local reading with a later UTC minute implies a different
        // offset: this is exactly the repeated fall-back hour.
        assert_eq!(first.offset_minutes, 180);
        assert_eq!(second.offset_minutes, 120);
        assert_eq!(first.local, second.local);
        assert_eq!(
            build_ring_overlay(&list, monday, first.utc_minute, &zone)
                .unwrap()
                .overlay
                .caption
                .unwrap()
                .state,
            "До конца: 63 ч 00 мин"
        );
        assert_eq!(
            build_ring_overlay(&list, monday, second.utc_minute, &zone)
                .unwrap()
                .overlay
                .caption
                .unwrap()
                .state,
            "До конца: 62 ч 00 мин"
        );
    }

    #[test]
    fn commit_rings_saves_the_draft_and_errors_keep_the_previous_saved_list() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "w-clock-main-commit-{}-{unique}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let storage = Storage::in_dir(&dir);
        let mut state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        state.storage = Some(storage.clone());
        let draft = deepseek_list(2);
        WINDOW_STATE.with(|cell| *cell.borrow_mut() = Some(state));

        assert_eq!(commit_rings(std::ptr::null_mut(), &draft), Ok(()));
        let after = WINDOW_STATE.with(|cell| {
            let borrow = cell.borrow();
            let state = borrow.as_ref().unwrap();
            assert_eq!(state.saved, draft);
            assert!(state.preview.is_none());
            state.saved.clone()
        });
        assert_eq!(after, draft);
        assert_eq!(storage.load().unwrap().list, draft);

        let mut invalid = draft.clone();
        invalid.rings[0].thickness = 0;
        let error = commit_rings(std::ptr::null_mut(), &invalid).unwrap_err();
        assert!(error.contains("thickness"), "got {error}");
        let still_saved = WINDOW_STATE.with(|cell| {
            let borrow = cell.borrow();
            borrow.as_ref().unwrap().saved.clone()
        });
        assert_eq!(still_saved, draft);
        assert_eq!(storage.load().unwrap().list, draft);

        // A storage path that is a file refuses the save: the saved list and
        // the preview stay as they were.
        let blocked = dir.join("blocked-file");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let blocked_storage = Storage::in_dir(&blocked);
        let mut previewed = draft.clone();
        previewed.set_color(0, "#abcdef").unwrap();
        WINDOW_STATE.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let state = borrow.as_mut().unwrap();
            state.storage = Some(blocked_storage);
            state.preview = Some(previewed.clone());
        });
        assert!(commit_rings(std::ptr::null_mut(), &previewed).is_err());
        WINDOW_STATE.with(|cell| {
            let borrow = cell.borrow();
            let state = borrow.as_ref().unwrap();
            assert_eq!(state.saved, draft);
            assert_eq!(state.preview.as_ref(), Some(&previewed));
        });

        WINDOW_STATE.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- R3/R4 review regressions -----------------------------------------

    #[test]
    fn centered_destination_keeps_one_integer_anchor_through_parity_changes() {
        // R3 regression: 600 -> 611 -> 600 from x=0 used to give -6 -> -1.
        let mut rect = RECT { left: 0, top: 0, right: 600, bottom: 600 };
        let (x, y) = centered_destination(&rect, 611, 611);
        assert_eq!((x, y), (-5, -5));
        rect = RECT { left: x, top: y, right: x + 611, bottom: y + 611 };
        assert_eq!(rect.left + (rect.right - rect.left) / 2, 300);

        let (x, y) = centered_destination(&rect, 600, 600);
        assert_eq!((x, y), (0, 0));
        rect = RECT { left: x, top: y, right: x + 600, bottom: y + 600 };
        assert_eq!((rect.left, rect.top), (0, 0));

        // Repeated odd/even thickness steps never walk the clock away.
        for step in 0..20 {
            for width in [611_i32, 600] {
                let (x, y) = centered_destination(&rect, width, width);
                assert_eq!(x + width / 2, 300, "step {step} width {width}");
                assert_eq!(y + width / 2, 300, "step {step} width {width}");
                rect = RECT { left: x, top: y, right: x + width, bottom: y + width };
            }
        }
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (0, 0, 600, 600)
        );
    }

    #[test]
    fn demo_clock_has_no_rings_and_ignores_saved_or_previewed_schedules() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let mut state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        let with_rings = state.prepare_view().unwrap();
        assert_eq!(with_rings.presentation.width, 648);
        state.demo_enabled = true;
        state.preview = Some(ScheduleList::starter());
        let original = state.prepare_view().unwrap();
        assert_eq!(
            (original.presentation.width, original.presentation.height),
            (640, 640)
        );
        assert_ne!(original.presentation.bgra, with_rings.presentation.bgra);
        assert!(state.active_list().is_empty());
        assert_eq!(
            state.preview_presentation(96, HOVER_LOGICAL_SIDE).unwrap().width,
            400
        );
        assert!(!schedules_menu_enabled(true));
        assert!(schedules_menu_enabled(false));
        assert!(!week_arc_menu_enabled(true));
        assert!(week_arc_menu_enabled(false));
    }

    #[test]
    fn demo_startup_does_not_resolve_or_read_user_storage() {
        let (list, storage, warning) = load_initial_schedules(true).unwrap();
        assert!(list.is_empty());
        assert!(storage.is_none());
        assert!(warning.is_none());
    }

    #[test]
    fn demo_refuses_preview_and_commit_without_touching_saved_state_or_storage() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let mut state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        state.demo_enabled = true;
        state.storage = None;
        WINDOW_STATE.with(|cell| *cell.borrow_mut() = Some(state));
        let draft = deepseek_list(2);
        assert!(preview_rings(std::ptr::null_mut(), &draft).is_err());
        assert!(commit_rings(std::ptr::null_mut(), &draft).is_err());
        WINDOW_STATE.with(|cell| {
            let borrow = cell.borrow();
            let state = borrow.as_ref().unwrap();
            assert_eq!(state.saved, ScheduleList::starter());
            assert!(state.preview.is_none());
            assert!(state.frame.is_none());
            assert!(state.storage.is_none());
        });
        WINDOW_STATE.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
    }

    // ---- R6: hover preview fit ---------------------------------------------

    #[test]
    fn oversized_hover_preview_is_shrunk_to_the_work_area_and_spares_the_taskbar_cursor() {
        let monitor = rect(0, 0, 1920, 1080);
        let work = rect(0, 0, 1920, 1040);
        let cursor = POINT { x: 960, y: 1060 };
        // R6 regression: an unshrunk 1065 px ring-expanded hover frame covered
        // the taskbar cursor under a 1920x1040 work area.
        assert!(rect_contains_point(
            &hover_preview_rect(cursor, &monitor, &work, 1065),
            cursor
        ));
        let side = hover_fit_side(1065, &work);
        assert_eq!(side, 1040);
        let placed = hover_preview_rect(cursor, &monitor, &work, side);
        assert!(!rect_contains_point(&placed, cursor));
        assert!(placed.left >= work.left && placed.top >= work.top);
        assert!(placed.right <= work.right && placed.bottom <= work.bottom);

        // The finished square buffer really is reduced to that side.
        let frame = Presentation {
            width: 40,
            height: 40,
            bgra: vec![255_u8; 40 * 40 * 4],
        };
        let small_work = rect(0, 0, 32, 20);
        let fitted = hover_fit_presentation(frame, &small_work).unwrap();
        assert_eq!((fitted.width, fitted.height), (20, 20));
        assert_eq!(fitted.bgra.len(), 20 * 20 * 4);

        // Smaller previews and already-fitting frames are not touched.
        assert_eq!(hover_fit_side(400, &work), 400);
        assert_eq!(hover_fit_side(1, &work), 1);
    }

    // ---- R5: optimistic save conflict --------------------------------------

    #[test]
    fn commit_rings_refuses_to_overwrite_a_list_changed_after_the_dialog_opened() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "w-clock-main-conflict-{}-{unique}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let storage = Storage::in_dir(&dir);
        let mut state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        state.storage = Some(storage.clone());
        WINDOW_STATE.with(|cell| *cell.borrow_mut() = Some(state));

        // Another window saved after this dialog had been opened over starter.
        let other = deepseek_list(3);
        storage.save(&other).unwrap();
        let draft = deepseek_list(2);
        let error = commit_rings(std::ptr::null_mut(), &draft).unwrap_err();
        assert!(error.contains("Конфликт"), "got {error}");
        WINDOW_STATE.with(|cell| {
            let borrow = cell.borrow();
            let state = borrow.as_ref().unwrap();
            assert_eq!(state.saved, ScheduleList::starter());
            assert!(state.preview.is_none());
        });
        assert_eq!(storage.load().unwrap().list, other);

        WINDOW_STATE.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- C-INNER-RINGS T-003: independent week-arc menu toggle -------------

    fn new_temp_storage(tag: &str) -> (std::path::PathBuf, Storage) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "w-clock-main-{tag}-{}-{unique}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let storage = Storage::in_dir(&dir);
        (dir, storage)
    }

    #[test]
    fn week_arc_load_defaults_true_reads_false_and_warns_without_losing_schedules() {
        let (dir, storage) = new_temp_storage("week-arc-load");
        let list = ScheduleList::starter();
        storage.save(&list).unwrap();
        let schedules_before = std::fs::read(storage.state_path()).unwrap();

        assert_eq!(load_initial_week_arc(false, Some(&storage)), (true, None));
        assert!(!storage.week_arc_path().exists());

        storage.save_week_arc_if_unchanged(true, false).unwrap();
        assert_eq!(load_initial_week_arc(false, Some(&storage)), (false, None));
        assert_eq!(std::fs::read(storage.state_path()).unwrap(), schedules_before);
        assert_eq!(storage.load().unwrap().list, list);

        std::fs::write(storage.week_arc_path(), b"not a boolean").unwrap();
        let (value, warning) = load_initial_week_arc(false, Some(&storage));
        assert!(value, "a read error falls back to the enabled default");
        let warning = warning.expect("the read error is reported as a warning");
        assert!(warning.contains("Красная дуга недели"), "got {warning}");
        assert_eq!(std::fs::read(storage.state_path()).unwrap(), schedules_before);
        assert_eq!(storage.load().unwrap().list, list);

        // --demo does not read the invalid week-arc preference at all.
        assert_eq!(load_initial_week_arc(true, Some(&storage)), (true, None));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn week_arc_toggle_saves_only_the_flag_keeps_preview_draft_and_saved_list() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let (dir, storage) = new_temp_storage("week-arc-toggle");
        let list = ScheduleList::starter();
        storage.save(&list).unwrap();
        let schedules_before = std::fs::read(storage.state_path()).unwrap();

        let mut state = ring_state(list.clone(), UtcSource { local: local_time, utc });
        state.storage = Some(storage.clone());
        let mut draft = state.saved.clone();
        draft.set_color(0, "#123456").unwrap();
        draft.add(Schedule::deepseek()).unwrap();
        state.preview = Some(draft.clone());

        let before = state.prepare_view().unwrap();
        let before_hover = state.preview_presentation(96, HOVER_LOGICAL_SIDE).unwrap();

        assert_eq!(toggle_week_arc_setting(&mut state), Ok(false));
        assert!(!state.show_week_arc);
        assert_eq!(state.preview.as_ref(), Some(&draft));
        assert_eq!(state.saved, list);
        assert_eq!(storage.load_week_arc().unwrap(), false);
        assert_eq!(storage.load().unwrap().list, list);
        assert_eq!(std::fs::read(storage.state_path()).unwrap(), schedules_before);

        let after = state.prepare_view().unwrap();
        assert_eq!(after.presentation.width, before.presentation.width);
        assert_eq!(after.presentation.height, before.presentation.height);
        assert_ne!(after.presentation.bgra, before.presentation.bgra);
        let after_hover = state.preview_presentation(96, HOVER_LOGICAL_SIDE).unwrap();
        assert_eq!(after_hover.width, before_hover.width);
        assert_ne!(after_hover.bgra, before_hover.bgra);

        assert_eq!(toggle_week_arc_setting(&mut state), Ok(true));
        assert!(state.show_week_arc);
        assert!(storage.load_week_arc().unwrap());
        assert_eq!(state.preview.as_ref(), Some(&draft));
        assert_eq!(state.saved, list);
        assert_eq!(std::fs::read(storage.state_path()).unwrap(), schedules_before);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn week_arc_toggle_failure_and_conflict_keep_the_old_flag_state_and_frame() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let (dir, storage) = new_temp_storage("week-arc-save");
        let list = ScheduleList::starter();
        storage.save(&list).unwrap();
        let blocked_path = dir.join("blocked-file");
        std::fs::write(&blocked_path, b"not a directory").unwrap();
        let blocked = Storage::in_dir(&blocked_path);

        let mut state = ring_state(list.clone(), UtcSource { local: local_time, utc });
        state.storage = Some(blocked);
        match state.prepare_view() {
            Ok(before) => state.adopt_view(before),
            Err(error) => panic!("baseline view must render: {error}"),
        }
        let before_frame = state.frame.as_ref().unwrap().bgra.clone();
        let error = toggle_week_arc_setting(&mut state).unwrap_err();
        assert!(!error.is_empty());
        assert!(state.show_week_arc, "a failed save keeps the old flag");
        assert_eq!(state.saved, list);
        assert!(state.preview.is_none());
        assert_eq!(state.frame.as_ref().unwrap().bgra, before_frame);
        assert!(!storage.week_arc_path().exists());

        // Another window hid the arc after this one loaded true: the stale
        // expected value is refused and neither side is overwritten.
        state.storage = Some(storage.clone());
        storage.save_week_arc_if_unchanged(true, false).unwrap();
        let error = toggle_week_arc_setting(&mut state).unwrap_err();
        assert!(error.contains("Конфликт"), "got {error}");
        assert!(state.show_week_arc, "the old in-memory flag is kept");
        assert!(!storage.load_week_arc().unwrap(), "the other window's value is kept");
        assert_eq!(storage.load().unwrap().list, list);
        assert_eq!(state.frame.as_ref().unwrap().bgra, before_frame);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn demo_week_arc_never_reads_or_writes_the_preference() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let (dir, storage) = new_temp_storage("week-arc-demo");
        storage.save_week_arc_if_unchanged(true, false).unwrap();
        let saved_file = std::fs::read(storage.week_arc_path()).unwrap();

        assert_eq!(load_initial_week_arc(true, Some(&storage)), (true, None));

        let mut state = ring_state(ScheduleList::starter(), UtcSource { local: local_time, utc });
        state.demo_enabled = true;
        state.storage = Some(storage.clone());
        state.show_week_arc = true;
        let error = toggle_week_arc_setting(&mut state).unwrap_err();
        assert!(error.contains("--demo"), "got {error}");
        assert!(state.show_week_arc);
        assert_eq!(state.saved, ScheduleList::starter());
        assert_eq!(std::fs::read(storage.week_arc_path()).unwrap(), saved_file);
        assert!(!storage.load_week_arc().unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn week_arc_menu_item_is_checked_only_while_the_arc_is_shown() {
        assert_eq!(week_arc_menu_flags(true), MF_STRING | MF_CHECKED);
        assert_eq!(week_arc_menu_flags(false), MF_STRING);
        assert_eq!(week_arc_menu_flags(false) & MF_CHECKED, 0);
    }

    #[test]
    fn week_arc_flag_reaches_scaled_hover_and_dwm_frames() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let mut state = ring_state(ScheduleList::starter(), UtcSource { local: local_time, utc });
        let list = state.saved.clone();

        let scaled_on = state.prepare_view_for(&list, 704.0).unwrap();
        let hover_on = state.preview_presentation(96, HOVER_LOGICAL_SIDE).unwrap();
        let frame_on = state.prepare_view().unwrap();
        let thumb_on = thumbnail_pixels(&frame_on.presentation, 160).unwrap();

        state.show_week_arc = false;

        let scaled_off = state.prepare_view_for(&list, 704.0).unwrap();
        let hover_off = state.preview_presentation(96, HOVER_LOGICAL_SIDE).unwrap();
        let frame_off = state.prepare_view().unwrap();
        let thumb_off = thumbnail_pixels(&frame_off.presentation, 160).unwrap();

        assert_eq!(
            (scaled_off.presentation.width, scaled_off.presentation.height),
            (scaled_on.presentation.width, scaled_on.presentation.height)
        );
        assert_ne!(scaled_off.presentation.bgra, scaled_on.presentation.bgra);
        assert_eq!((hover_off.width, hover_off.height), (hover_on.width, hover_on.height));
        assert_ne!(hover_off.bgra, hover_on.bgra);
        assert_eq!(
            (frame_off.presentation.width, frame_off.presentation.height),
            (frame_on.presentation.width, frame_on.presentation.height)
        );
        assert_ne!(frame_off.presentation.bgra, frame_on.presentation.bgra);
        assert_ne!(thumb_off, thumb_on);
    }

    // ---- T-007: calendar coordinator -> projection -> one published frame ----

    use crate::calendar_sync::coordinator::{
        CollectionStatus, CollectionView, ProfileView, SnapshotView,
    };
    use crate::calendar_sync::ProfileKey;
    use crate::calendar_sync::zone::{CalendarZone, WindowsZoneKey};
    use chrono::{TimeZone, Utc};
    use w_clock_calendar::{
        CalendarEvent, CalendarStore, Credentials, HttpResponse, ProfileId, TransportError,
    };

    struct NeverTransport;

    impl w_clock_calendar::Transport for NeverTransport {
        fn send(
            &self,
            _request: &w_clock_calendar::HttpRequest,
        ) -> Result<HttpResponse, TransportError> {
            Err(TransportError::Other)
        }
    }

    struct MoscowZoneProbe;

    impl WindowsTimeZoneProbe for MoscowZoneProbe {
        fn key(&self) -> Result<WindowsZoneKey, ZoneUnavailable> {
            Ok(WindowsZoneKey::new("Russian Standard Time", false))
        }

        fn offset_minutes_at(&self, _utc_minute: i64) -> Option<i32> {
            Some(180)
        }
    }

    fn moscow_calendar_zone(monday: ScheduleDate) -> CalendarZone {
        CalendarZoneCache::new()
            .update(&MoscowZoneProbe, monday)
            .expect("the Moscow fixture week verifies")
    }

    fn calendar_test_profile_id() -> ProfileId {
        let mut store = CalendarStore::new(Arc::new(NeverTransport));
        store.login(Credentials::new("alice@example.test", "fixture-app-password").unwrap())
    }

    fn calendar_event_fixture() -> CalendarEvent {
        CalendarEvent {
            uid: "fixture-event".to_owned(),
            recurrence_id: None,
            title: "Встреча".to_owned(),
            location: None,
            start: Utc.with_ymd_and_hms(2026, 12, 28, 6, 0, 0).single().unwrap(),
            end: Utc.with_ymd_and_hms(2026, 12, 28, 7, 0, 0).single().unwrap(),
            all_day: false,
            start_date: None,
            end_date: None,
            transparent: false,
            tentative: false,
        }
    }

    /// A complete immutable view for one fixture account and one Moscow week.
    fn calendar_view_fixture(
        version: u64,
        zone: &CalendarZone,
        id: ProfileId,
        authorized: bool,
        with_event: bool,
    ) -> CalendarView {
        let href = url::Url::parse(
            "https://caldav.yandex.ru/calendars/alice%40example.test/main/",
        )
        .unwrap();
        let snapshot = if with_event {
            Some(SnapshotView {
                fetched_at: std::time::UNIX_EPOCH,
                events: Arc::from(vec![calendar_event_fixture()]),
            })
        } else {
            None
        };
        CalendarView {
            version,
            sampled_at: std::time::UNIX_EPOCH,
            zone: Some(zone.clone()),
            appearance: crate::calendar_sync::appearance::CalendarAppearance::default(),
            styles: Vec::new(),
            appearance_receipt: None,
            profiles: vec![ProfileView {
                key: ProfileKey::yandex("alice@example.test"),
                profile: Some(id),
                principal: Some(
                    url::Url::parse(
                        "https://caldav.yandex.ru/principals/alice%40example.test/",
                    )
                    .unwrap(),
                ),
                paused: false,
                interval_minutes: 5,
                deleting: false,
                authorized,
                recovering: false,
                in_flight: false,
                next_refresh_at: None,
                retry_after_until: None,
                last_attempt_at: None,
                last_error: None,
                storage_error: None,
                collections: vec![CollectionView {
                    href,
                    display_name: None,
                    selected: true,
                    visible: true,
                    forbidden: false,
                    status: if authorized {
                        CollectionStatus::Ready
                    } else {
                        CollectionStatus::Unauthorized
                    },
                    last_attempt_at: None,
                    last_success_at: None,
                    last_success_age: None,
                    error: None,
                    next_attempt_at: None,
                    snapshot,
                }],
            }],
            google_accounts: Vec::new(),
            notice: None,
        }
    }

    #[test]
    fn calendar_layers_follow_all_local_layers_and_keep_the_local_center_countdown() {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        let monday = local_monday_of(&local_time).unwrap();
        let zone = moscow_calendar_zone(monday);
        let id = calendar_test_profile_id();
        let view = calendar_view_fixture(7, &zone, id, true, true);

        let prepared = prepare_view_with(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&view),
        )
        .unwrap();
        let baseline = prepare_view_with(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &MoscowZoneProbe,
            None,
        )
        .unwrap();

        let projection = prepared.calendar.as_ref().expect("calendar projection");
        assert_eq!(projection.view_version, 7);
        assert_eq!(prepared.calendar_view_version, 7);
        assert_eq!(projection.local_layer_count, 1);
        assert_eq!(projection.layers.len(), 1);
        // The absolute shared-overlay index follows all local layers.
        assert_eq!(projection.layers[0].layer_index, 1);
        assert_eq!(projection.layers[0].ring.color, [54, 112, 168]);
        assert_eq!(projection.layers[0].ring.thickness, 4);
        assert_eq!(projection.layers[0].ring.active_ranges, vec![(540, 600)]);
        assert_eq!(projection.instances.len(), 1);
        assert_eq!(projection.instances[0].layer_index, 1);
        // One geometry: the calendar band is in the same LayoutReport as the
        // local band and its layer_index matches the projection.
        assert!(prepared.layout.band_for_layer(1).is_some());
        assert!(baseline.layout.band_for_layer(1).is_none());
        assert!(prepared.presentation.width > baseline.presentation.width);

        // The centre countdown is still the local schedule's caption; the
        // projection has no caption field and never replaces it.
        let centre = |view: &PreparedView| -> Vec<String> {
            view.layout
                .texts
                .iter()
                .filter(|text| {
                    matches!(
                        text.role,
                        paper::TextRole::RingName | paper::TextRole::RingCountdown
                    )
                })
                .map(|text| text.text.clone())
                .collect()
        };
        assert!(!centre(&prepared).is_empty());
        assert_eq!(centre(&prepared), centre(&baseline));
    }


    #[test]
    fn published_frame_layout_and_time_build_the_tooltip_for_the_adopted_view() {
        let local_time = local(2026, 12, 28, 10, 0, 45, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let mut state = ring_state(ScheduleList::starter(), UtcSource { local: local_time, utc });
        let monday = local_monday_of(&local_time).unwrap();
        let zone = moscow_calendar_zone(monday);
        let id = calendar_test_profile_id();
        let view = calendar_view_fixture(7, &zone, id, true, true);
        let prepared = prepare_view_with(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&view),
        )
        .unwrap();
        let expected_local_second = prepared.local_second;
        state.adopt_view(prepared);
        let frame = state.frame.as_ref().expect("adopted frame");
        // One publication carries the frame's genuine UTC minute and local
        // dial second together with its layout, projection and instance index.
        assert_eq!(frame.utc_minute, utc);
        assert_eq!(frame.utc_second, utc * 60 + 45);
        assert_eq!(frame.local_second, expected_local_second);
        assert_eq!(expected_local_second, 10 * 3600 + 45);
        let projection = frame.calendar.as_deref().expect("calendar in frame");
        assert_eq!(projection.layers.len(), 1);
        let layer_index = projection.layers[0].layer_index;
        let band = frame.layout.band_for_layer(layer_index).expect("calendar band");
        let angle = (9 * 3600 + 30 * 60) as f32 * 360.0 / 604_800.0;
        let point = paper::Point::from_polar(frame.layout.center, band.centerline_radius, angle);
        let target = crate::calendar_sync::tooltip::target_at_physical(
            &frame.layout,
            frame.presentation.width,
            projection,
            point.x,
            point.y,
        )
        .expect("calendar target from the displayed layout");
        assert_eq!(target.layer_index, layer_index);
        let tip = crate::calendar_sync::tooltip::build_tooltip(
            projection,
            target.layer_index,
            target.dial_second,
            crate::calendar_sync::tooltip::TooltipNow {
                utc_second: frame.utc_second,
                local_second: frame.local_second,
            },
        )
        .expect("matches from the same displayed frame");
        assert_eq!(tip.matches.len(), 1);
        assert_eq!(tip.matches[0].title, "Встреча");
        // At 10:00 MSK the 09:00–10:00 event has ended: it is listed at its
        // dial angle without a countdown; the local centre caption is untouched.
        assert_eq!(tip.matches[0].countdown, None);

        // A fresh same-zone/same-week sample is used for seconds without
        // touching this publication (no frame re-projection or re-render).
        {
            let fresh = crate::calendar_sync::tooltip::TooltipNow {
                utc_second: utc * 60 + 46,
                local_second: 10 * 3600 + 46,
            };
            state.source = Box::new(UtcSource {
                local: local(2026, 12, 28, 10, 0, 46, 0),
                utc,
            });
            let frame = state.frame.as_ref().expect("frame unchanged");
            let projection = frame.calendar.as_deref().unwrap();
            let now = tooltip_now_for_frame(&state, frame, projection);
            assert_eq!(now, fresh);
            assert_eq!(frame.utc_second, utc * 60 + 45, "frame was not re-projected");
            assert_eq!(frame.local_second, 10 * 3600 + 45);
        }
        // A sample from another week (same offset) must not reinterpret the
        // displayed week: the helper falls back to the frame's own second.
        {
            state.source = Box::new(UtcSource {
                local: local(2027, 1, 4, 10, 0, 46, 0),
                utc: utc + 7 * 1440,
            });
            let frame = state.frame.as_ref().expect("frame unchanged");
            let projection = frame.calendar.as_deref().unwrap();
            let now = tooltip_now_for_frame(&state, frame, projection);
            assert_eq!(now.utc_second, utc * 60 + 45);
            assert_eq!(now.local_second, 10 * 3600 + 45);
        }
    }

    #[test]
    fn an_empty_visible_local_ring_is_still_counted_before_calendar_layers() {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let mut list = ScheduleList::new();
        list.add(Schedule::deepseek()).unwrap();
        let mut empty = Schedule::deepseek();
        empty.name = "Пусто".to_owned();
        empty.countdown = false;
        empty.week = Default::default();
        empty.holiday.clear();
        empty.workday.clear();
        empty.exceptions.clear();
        list.add(empty).expect("valid empty-week schedule");
        let state = ring_state(list, UtcSource { local: local_time, utc });
        let monday = local_monday_of(&local_time).unwrap();
        let zone = moscow_calendar_zone(monday);
        let id = calendar_test_profile_id();
        let view = calendar_view_fixture(3, &zone, id, true, true);

        let prepared = prepare_view_with(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&view),
        )
        .unwrap();
        let projection = prepared.calendar.as_ref().expect("calendar projection");
        // Both visible local layers count (the empty one included), so the
        // first calendar layer is 2, exactly as its Paper band reports.
        assert_eq!(projection.local_layer_count, 2);
        assert_eq!(projection.layers[0].layer_index, 2);
        assert!(prepared.layout.band_for_layer(0).is_some());
        assert!(prepared.layout.band_for_layer(1).is_none(), "empty local layer takes no space");
        assert!(prepared.layout.band_for_layer(2).is_some());
    }

    #[test]
    fn a_revoked_view_removes_calendar_layers_and_index_from_the_next_frame() {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let mut state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        let monday = local_monday_of(&local_time).unwrap();
        let zone = moscow_calendar_zone(monday);
        let id = calendar_test_profile_id();
        let good = calendar_view_fixture(7, &zone, id, true, true);
        let prepared = prepare_view_with(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&good),
        )
        .unwrap();
        state.adopt_view(prepared);
        assert!(state.displayed_calendar().is_some());
        assert!(state.displayed_band(1).is_some());

        // The same profile is revoked (401): the new immutable view has no
        // visible collection, so the next frame drops layers, band and index.
        let revoked = calendar_view_fixture(8, &zone, id, false, true);
        let after = prepare_view_with(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&revoked),
        )
        .unwrap();
        // An empty projection (no visible layers) is a valid, current
        // value: what matters is that the revoked old layers/index are gone.
        let projection = after.calendar.as_ref().expect("current empty projection");
        assert!(projection.layers.is_empty());
        assert!(projection.instances.is_empty());
        assert_eq!(projection.view_version, 8);
        assert_eq!(after.calendar_view_version, 8);
        assert!(after.layout.band_for_layer(1).is_none());
        state.adopt_view(after);
        assert!(state.displayed_calendar().unwrap().layers.is_empty());
        assert!(state.displayed_band(1).is_none());
        assert_eq!(state.calendar_applied_version(), 8);
        assert_eq!(state.frame.as_ref().unwrap().layout.rings.len(), 1);
    }

    #[test]
    fn a_failed_frame_with_stale_calendar_data_hides_until_a_safe_frame_exists() {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let mut state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        let monday = local_monday_of(&local_time).unwrap();
        let zone = moscow_calendar_zone(monday);
        let id = calendar_test_profile_id();
        let good = calendar_view_fixture(7, &zone, id, true, true);
        let prepared = prepare_view_with(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&good),
        )
        .unwrap();
        state.adopt_view(prepared);

        // Force the next normal frame to fail at render time (diameter 1 is
        // refused). The old frame still contains calendar layers, so the
        // safe fallback must act even though refresh_once returned Err.
        state.diameter_logical_px = 1.0;
        WINDOW_STATE.with(|cell| *cell.borrow_mut() = Some(state));
        do_refresh(std::ptr::null_mut());
        let hidden = WINDOW_STATE
            .with(|cell| cell.borrow().as_ref().unwrap().calendar_hidden);
        assert!(hidden, "stale calendar frame stayed visible after a render error");
        // do_refresh armed a thread timer on the null placeholder; stop it.
        let _ = unsafe { KillTimer(std::ptr::null_mut(), TIMER_MINUTE) };
        let mut state = WINDOW_STATE.with(|cell| cell.borrow_mut().take()).unwrap();

        // With the failure gone a safe frame (no calendar layer) is built and
        // adopted; the old projection/index cannot survive in it.
        state.diameter_logical_px = 640.0;
        let safe = state.prepare_safe_view().expect("safe view");
        assert!(safe.calendar.is_none());
        assert!(safe.layout.band_for_layer(1).is_none());
        state.adopt_view(safe);
        assert!(state.displayed_calendar().is_none());
        assert!(state.displayed_band(1).is_none());
    }

    #[test]
    fn a_new_week_hides_the_previous_week_projection_even_with_the_old_view() {
        let old_local = local(2026, 12, 28, 10, 0, 0, 0);
        let old_monday = local_monday_of(&old_local).unwrap();
        let old_zone = moscow_calendar_zone(old_monday);
        let id = calendar_test_profile_id();
        let view = calendar_view_fixture(7, &old_zone, id, true, true);

        // The next week: the coordinator still holds the old view/zone until
        // sync_zone is processed, but the freshly verified zone differs, so
        // project() refuses the old week and no old event reaches the frame.
        let new_local = local(2027, 1, 4, 10, 0, 0, 0);
        let new_utc = schedule_utc_minute(2027, 1, 4, 7, 0);
        let new_state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: new_local, utc: new_utc },
        );
        let prepared = prepare_view_with(
            &new_state.renderer,
            640.0,
            new_state.source.as_ref(),
            false,
            &new_state.saved,
            new_state.show_week_arc,
            &new_state.calendar_zone,
            &MoscowZoneProbe,
            Some(&view),
        )
        .unwrap();
        let verified = prepared.calendar_zone.as_ref().expect("new week verified");
        assert_ne!(verified.version(), old_zone.version());
        assert!(prepared.calendar.is_none(), "old-week projection leaked into a new week");
        assert_eq!(prepared.calendar_view_version, 7);
        assert!(prepared.layout.band_for_layer(1).is_none());
    }

    fn wait_until_condition(mut check: impl FnMut() -> bool, what: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !check() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn a_failed_refresh_handles_its_version_without_reposting_and_still_takes_a_newer_one() {
        // A baseline local frame exists, so a failed refresh keeps it (not fatal).
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let mut state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        let baseline = state.prepare_view().unwrap();
        assert_eq!(baseline.calendar_view_version, 0);
        state.adopt_view(baseline);
        assert_eq!(state.frame.as_ref().unwrap().calendar_view_version, 0);

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "w-clock-t007-handled-{}-{unique}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let window = CalendarWindow::spawn_with_transport(
            dir.join("calendar-vault.bin"),
            Arc::new(NeverTransport),
            Arc::new(crate::calendar_sync::coordinator::SystemCalendarClock),
        );
        wait_until_condition(|| window.is_ready(), "calendar coordinator ready");
        // Wait for the owner's first publish (version 1 -> 2); after that the
        // empty vault has no work and no further version appears by itself.
        wait_until_condition(
            || window.view().map_or(false, |view| view.version >= 2),
            "the first owner publish",
        );
        // Pre-bind the same verified zone the baseline frame holds, so the
        // failed refresh does not produce an unrelated set_zone version bump.
        let zone_state = state
            .calendar_zone
            .state()
            .expect("the baseline frame verified a zone state");
        window.sync_zone(&zone_state);
        if let Ok(zone) = &zone_state {
            wait_until_condition(
                || {
                    window.view().map_or(false, |view| {
                        view.zone.as_ref() == Some(zone)
                            && window.pending_version() >= view.version
                    })
                },
                "the baseline zone bound in the coordinator",
            );
        }
        // A deliberately invalid HWND: PostMessage fails and is counted, which
        // also gives the lost-notification path a deterministic fake.
        assert!(window.attach(1 as *mut std::ffi::c_void));
        state.calendar = Some(window);
        WINDOW_STATE.with(|cell| *cell.borrow_mut() = Some(state));

        // First message: the refresh fails in present_layered (no real window).
        on_calendar_view_message(std::ptr::null_mut());
        let (handled, published, view_version, failures, due) = WINDOW_STATE.with(|cell| {
            let state = cell.borrow();
            let state = state.as_ref().unwrap();
            (
                state.calendar_handled_version,
                state.calendar_applied_version(),
                state.calendar_view().unwrap().version,
                state.calendar.as_ref().unwrap().post_stats().1,
                state.calendar_view_due(),
            )
        });
        assert_eq!(handled, view_version, "the announced version is handled");
        assert_eq!(published, 0, "a failed frame is not marked as published");
        assert!(!due, "the same failed version must not be due again");
        // The failed PostMessage of the first notification is the only attempt:
        // finish_notification(handled) did not re-post the same version.
        assert_eq!(failures, 1, "a failed version was re-posted in a loop");

        // The minute-timer retry of the same error is allowed and changes nothing.
        do_refresh(std::ptr::null_mut());
        let after_timer = WINDOW_STATE.with(|cell| {
            let state = cell.borrow();
            let state = state.as_ref().unwrap();
            (
                state.calendar_handled_version,
                state.calendar_applied_version(),
                state.calendar.as_ref().unwrap().post_stats().1,
            )
        });
        assert_eq!(after_timer.0, view_version);
        assert_eq!(after_timer.1, 0);
        assert_eq!(after_timer.2, failures, "timer retry re-posted the same version");

        // A genuinely newer view arrives while the failure persists: it is
        // due immediately (the failed PostMessage is not a lost wakeup).
        WINDOW_STATE.with(|cell| {
            cell.borrow().as_ref().unwrap().calendar_tick();
        });
        wait_until_condition(
            || {
                WINDOW_STATE.with(|cell| {
                    let state = cell.borrow();
                    let state = state.as_ref().unwrap();
                    state.calendar_view().is_some_and(|view| {
                        view.version > view_version
                            && state.calendar.as_ref().unwrap().pending_version()
                                >= view.version
                    })
                })
            },
            "a newer coordinator view (and announcement) after the tick",
        );
        let (newer, failures_before) = WINDOW_STATE.with(|cell| {
            let state = cell.borrow();
            let state = state.as_ref().unwrap();
            (
                state.calendar_view().unwrap().version,
                state.calendar.as_ref().unwrap().post_stats().1,
            )
        });
        assert!(WINDOW_STATE.with(|cell| {
            cell.borrow().as_ref().unwrap().calendar_view_due()
        }), "a newer view must be due");
        assert!(failures_before > failures, "the notify PostMessage failed as scripted");

        on_calendar_view_message(std::ptr::null_mut());
        let (handled, published, failures_after, due) = WINDOW_STATE.with(|cell| {
            let state = cell.borrow();
            let state = state.as_ref().unwrap();
            (
                state.calendar_handled_version,
                state.calendar_applied_version(),
                state.calendar.as_ref().unwrap().post_stats().1,
                state.calendar_view_due(),
            )
        });
        assert_eq!(handled, newer, "the newer version was attempted");
        assert_eq!(published, 0, "still nothing new is claimed as shown");
        assert_eq!(failures_after, failures_before, "newer failed version re-posted");
        assert!(!due);
        // A duplicate notification for the same handled version does nothing
        // (no refresh attempt and no post).
        on_calendar_view_message(std::ptr::null_mut());
        assert_eq!(
            WINDOW_STATE.with(|cell| {
                cell.borrow().as_ref().unwrap().calendar.as_ref().unwrap().post_stats().1
            }),
            failures_after,
            "duplicate message re-posted the failed version"
        );

        let _ = unsafe { KillTimer(std::ptr::null_mut(), TIMER_MINUTE) };
        let state = WINDOW_STATE.with(|cell| cell.borrow_mut().take()).unwrap();
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_iconic_revocation_keeps_the_real_surface_at_risk_until_a_present_succeeds() {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let mut state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        let monday = local_monday_of(&local_time).unwrap();
        let zone = moscow_calendar_zone(monday);
        let id = calendar_test_profile_id();
        let good = calendar_view_fixture(7, &zone, id, true, true);
        let prepared = prepare_view_with(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&good),
        )
        .unwrap();
        assert!(prepared.shows_calendar());
        state.adopt_view(prepared);
        // A successful UpdateLayeredWindow of the calendar frame.
        state.note_surface_presented(true);
        assert!(state.calendar_surface_at_risk());

        // Revocation while minimized: refresh_once skips present_layered and
        // adopts the new empty projection. Exactly that state is simulated:
        // adopt without a present. The frame no longer knows about old pixels.
        let revoked = calendar_view_fixture(8, &zone, id, false, true);
        let after = prepare_view_with(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&revoked),
        )
        .unwrap();
        assert!(!after.shows_calendar());
        state.adopt_view(after);
        assert!(state
            .frame
            .as_ref()
            .unwrap()
            .calendar
            .as_ref()
            .map_or(true, |p| p.layers.is_empty()));
        assert!(
            state.surface_has_calendar,
            "adoption without a present must not clear the surface state"
        );
        assert!(
            state.calendar_surface_at_risk(),
            "the frame alone no longer sees the real old surface"
        );

        // Restore arrives (WM_SIZE, not SIZE_MINIMIZED) and the refresh fails
        // (diameter 1 is rejected).
        state.diameter_logical_px = 1.0;
        state.minimized = true;
        WINDOW_STATE.with(|cell| *cell.borrow_mut() = Some(state));
        on_size(std::ptr::null_mut(), 0);
        let hidden_after_failure =
            WINDOW_STATE.with(|cell| cell.borrow().as_ref().unwrap().calendar_hidden);
        assert!(
            hidden_after_failure,
            "surface risk did not trigger the calendar-safe fallback"
        );
        let _ = unsafe { KillTimer(std::ptr::null_mut(), TIMER_MINUTE) };
        let mut state = WINDOW_STATE.with(|cell| cell.borrow_mut().take()).unwrap();

        // Only a successful calendar-free present clears the surface risk.
        state.note_surface_presented(false);
        assert!(!state.surface_has_calendar);
        assert!(!state.calendar_surface_at_risk());
    }

    #[test]
    fn a_hidden_minimized_window_presents_then_returns_to_the_taskbar_minimized() {
        // Normal minimized refresh: skip the costly present as before.
        assert!(!refresh_must_present(true, false));
        assert!(refresh_must_present(false, false));
        // A window hidden while minimized must be presented before it is
        // returned to the taskbar; it is never restored by the program.
        assert!(refresh_must_present(true, true));
        assert!(refresh_must_present(false, true));
        assert_eq!(recovery_show_after_present(false, true), RecoveryShow::None);
        assert_eq!(recovery_show_after_present(false, false), RecoveryShow::None);
        assert_eq!(recovery_show_after_present(true, false), RecoveryShow::Normal);
        assert_eq!(recovery_show_after_present(true, true), RecoveryShow::Minimized);
    }

    #[test]
    fn demo_never_starts_the_calendar_bridge() {
        let before = crate::calendar_sync::window::startups();
        assert!(start_calendar_bridge(true).is_none());
        assert_eq!(
            crate::calendar_sync::window::startups(),
            before,
            "--demo must not start any calendar worker"
        );
    }

    // ---- T-009 appearance: all Paper paths, fresh-view preview, overflow ----

    use crate::calendar_sync::appearance::{CalendarStyle, WeekdaysPlacement};

    #[test]
    fn appearance_gap_and_outside_flow_reach_main_scaled_hover_and_local_preview_frames() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let mut state = ring_state(deepseek_list(2), UtcSource { local: local_time, utc });
        let baseline = state.prepare_view().unwrap();
        // Two thickness-4 rings with gap 2 inside: 640 + 2 * (4 + 4 + 2).
        assert_eq!((baseline.presentation.width, baseline.presentation.height), (660, 660));
        assert_eq!(baseline.layout.gap, 2);
        assert_eq!(baseline.layout.weekdays, paper::WeekdayPlacement::Inside);

        state.calendar_appearance_draft = Some(CalendarAppearanceDraft {
            appearance: CalendarAppearance { gap: 8, weekdays: WeekdaysPlacement::Outside },
            collections: Vec::new(),
            google_collections: Vec::new(),
        });
        let main = state.prepare_view().unwrap();
        // gap 8: 640 + 2 * (4 + 4 + 8) + 2 * 64 = 800.
        assert_eq!((main.presentation.width, main.presentation.height), (800, 800));
        assert_eq!(main.layout.gap, 8);
        assert_eq!(main.layout.weekdays, paper::WeekdayPlacement::Outside);

        let list = state.saved.clone();
        let scaled = state.prepare_view_for(&list, 704.0).unwrap();
        assert_eq!((scaled.presentation.width, scaled.presentation.height), (880, 880));
        assert_eq!(scaled.layout.gap, 8);

        // The local taskbar hover preview uses the same prepared appearance.
        let hover = state.preview_presentation(96, HOVER_LOGICAL_SIDE).unwrap();
        assert_eq!((hover.width, hover.height), (500, 500));

        // The larger frame is centred on the same integer anchor as before.
        let before = RECT { left: 100, top: 100, right: 760, bottom: 760 };
        let (x, y) = centered_destination(&before, 800, 800);
        assert_eq!(x + 400, before.left + 330);
        assert_eq!(y + 400, before.top + 330);
    }

    #[test]
    fn appearance_draft_overlays_a_fresh_calendar_view_without_mutating_it() {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let state = ring_state(ScheduleList::new(), UtcSource { local: local_time, utc });
        let monday = local_monday_of(&local_time).unwrap();
        let zone = moscow_calendar_zone(monday);
        let id = calendar_test_profile_id();
        let view = calendar_view_fixture(7, &zone, id, true, true);
        // A style entry of another principal never matches the same href/id.
        let mut stale = view.clone();
        let stale_key = crate::calendar_sync::identity::YandexCollectionKey::new(
            view.profiles[0].key.clone(),
            url::Url::parse("https://caldav.yandex.ru/principals/other%40example.test/")
                .unwrap(),
            view.profiles[0].collections[0].href.clone(),
        )
        .unwrap();
        stale.styles.push(crate::calendar_sync::appearance::CalendarStyleView {
            key: crate::calendar_sync::identity::CalendarCollectionKey::Yandex(stale_key),
            style: CalendarStyle::new([1, 2, 3], 8),
        });
        assert_eq!(
            stale.style_for(&stale.profiles[0], &stale.profiles[0].collections[0]),
            CalendarStyle::default()
        );
        let mut draft = CalendarAppearanceDraft::from_view(&view);
        assert_eq!(draft.collections.len(), 1);
        draft.appearance = CalendarAppearance { gap: 0, weekdays: WeekdaysPlacement::Outside };
        draft.collections[0].visible = false;

        let hidden = prepare_view_with_appearance(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&view),
            draft.appearance,
            Some(&draft),
        )
        .unwrap();
        // Empty local list + outside field: 640 + 2 * 64 = 768; the calendar is
        // hidden in the preview while the saved view stays visible and selected.
        assert_eq!((hidden.presentation.width, hidden.presentation.height), (768, 768));
        assert_eq!(hidden.layout.weekdays, paper::WeekdayPlacement::Outside);
        assert!(hidden.calendar.as_ref().unwrap().layers.is_empty());
        assert_eq!(view.appearance, CalendarAppearance::default());
        assert!(view.profiles[0].collections[0].visible);
        assert_eq!(view.style_for(&view.profiles[0], &view.profiles[0].collections[0]).color, [54, 112, 168]);

        draft.collections[0].visible = true;
        draft.collections[0].style = CalendarStyle::new([9, 8, 7], 8);
        let styled = prepare_view_with_appearance(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&view),
            draft.appearance,
            Some(&draft),
        )
        .unwrap();
        let projection = styled.calendar.as_ref().unwrap();
        assert_eq!(projection.layers.len(), 1);
        assert_eq!(projection.layers[0].ring.color, [9, 8, 7]);
        assert_eq!(projection.layers[0].ring.thickness, 8);
        // One thickness-8 calendar layer, gap 0 and outside field: 640+16+128.
        assert_eq!(styled.presentation.width, 784);
        assert!(styled.layout.band_for_layer(0).is_some());
        // Neither the saved view nor its style was changed by creating a frame.
        assert!(view.profiles[0].collections[0].visible);
        assert_eq!(view.style_for(&view.profiles[0], &view.profiles[0].collections[0]).thickness, 4);
    }

    #[test]
    fn appearance_preview_overflow_is_explained_without_installing_the_draft() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let mut state = ring_state(deepseek_list(500), UtcSource { local: local_time, utc });
        state.diameter_logical_px = MAX_DIAMETER_LOGICAL_PX;
        WINDOW_STATE.with(|cell| *cell.borrow_mut() = Some(state));
        let draft = CalendarAppearanceDraft {
            appearance: CalendarAppearance { gap: 8, weekdays: WeekdaysPlacement::Outside },
            collections: Vec::new(),
            google_collections: Vec::new(),
        };
        let error = preview_calendar_appearance(std::ptr::null_mut(), &draft).unwrap_err();
        assert!(error.contains("не помещается"), "{error}");
        assert!(error.contains("не сжаты"), "{error}");
        WINDOW_STATE.with(|cell| {
            let borrow = cell.borrow();
            let state = borrow.as_ref().unwrap();
            assert!(state.calendar_appearance_draft.is_none());
            assert!(state.frame.is_none());
            assert_eq!(state.diameter_logical_px, MAX_DIAMETER_LOGICAL_PX);
        });
        WINDOW_STATE.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
    }

    #[test]
    fn appearance_preview_timer_failure_keeps_the_old_frame_and_installs_nothing() {
        let local_time = local(2026, 12, 25, 13, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 25, 10, 0);
        let mut state = ring_state(deepseek_list(2), UtcSource { local: local_time, utc });
        let baseline = state.prepare_view().unwrap();
        assert_eq!(baseline.presentation.width, 660);
        state.adopt_view(baseline);
        WINDOW_STATE.with(|cell| *cell.borrow_mut() = Some(state));
        let draft = CalendarAppearanceDraft {
            appearance: CalendarAppearance { gap: 8, weekdays: WeekdaysPlacement::Outside },
            collections: Vec::new(),
            google_collections: Vec::new(),
        };
        // An invalid HWND makes SetTimer fail. The timer must be attempted
        // BEFORE present/adopt, so the Err truthfully means "not shown": the
        // previous frame and ShellState remain untouched.
        let error = preview_calendar_appearance(0xDEAD_BEEFusize as HWND, &draft).unwrap_err();
        assert!(error.contains("таймер"), "{error}");
        assert!(!error.contains("GetWindowRect"), "present must not be reached: {error}");
        WINDOW_STATE.with(|cell| {
            let borrow = cell.borrow();
            let state = borrow.as_ref().unwrap();
            assert!(state.calendar_appearance_draft.is_none());
            assert_eq!(state.frame.as_ref().unwrap().width, 660);
            assert_eq!(state.diameter_logical_px, 640.0);
        });
        WINDOW_STATE.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
    }

    // ---- T-006: one frame for mixed Yandex/Google rings ----

    use crate::calendar_sync::appearance::CalendarStyleView;
    use crate::calendar_sync::coordinator::{
        GoogleAccountView, GoogleCalendarView, GoogleDatedInstance, GoogleInstanceTime,
    };
    use crate::calendar_sync::google_store::GoogleAuthState;
    use crate::calendar_sync::identity::{
        CalendarCollectionKey, GoogleAccountKey, GoogleCalendarId, GoogleCalendarKey, GoogleEventId,
        GoogleSub, SessionGeneration, YandexCollectionKey,
    };

    fn t006_yandex_principal() -> url::Url {
        url::Url::parse("https://caldav.yandex.ru/principals/alice%40example.test/").unwrap()
    }

    /// Synthetic CalendarView from T-001: the first half of the thicknesses are
    /// Yandex rings, the rest Google rings of one account. No background sync.
    fn t006_mixed_view(zone: &CalendarZone, thicknesses: &[u8]) -> CalendarView {
        let id = calendar_test_profile_id();
        let week = *zone.calendar_week();
        let split = (thicknesses.len() + 1) / 2;
        let mut styles = Vec::new();
        let mut collections = Vec::new();
        for (index, thickness) in thicknesses.iter().enumerate().take(split) {
            let href = url::Url::parse(&format!(
                "https://caldav.yandex.ru/calendars/alice%40example.test/ring{index}/"
            ))
            .unwrap();
            let color = [(10 + index * 17) as u8, 20, 30];
            styles.push(CalendarStyleView {
                key: CalendarCollectionKey::Yandex(
                    YandexCollectionKey::new(
                        ProfileKey::yandex("alice@example.test"),
                        t006_yandex_principal(),
                        href.clone(),
                    )
                    .unwrap(),
                ),
                style: CalendarStyle::new(color, *thickness),
            });
            collections.push(CollectionView {
                href,
                display_name: Some(format!("Кольцо {index}")),
                selected: true,
                visible: true,
                forbidden: false,
                status: CollectionStatus::Ready,
                last_attempt_at: None,
                last_success_at: None,
                last_success_age: None,
                error: None,
                next_attempt_at: None,
                snapshot: Some(SnapshotView {
                    fetched_at: std::time::UNIX_EPOCH,
                    events: Arc::from(vec![calendar_event_fixture()]),
                }),
            });
        }
        let profiles = if split > 0 {
            vec![ProfileView {
                key: ProfileKey::yandex("alice@example.test"),
                profile: Some(id),
                principal: Some(t006_yandex_principal()),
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
            }]
        } else {
            Vec::new()
        };

        let google_account = GoogleAccountKey::new(GoogleSub::new("t006-sub").unwrap());
        let mut calendars = Vec::new();
        for (offset, thickness) in thicknesses.iter().enumerate().skip(split) {
            let calendar_id = GoogleCalendarId::new(format!("t006-cal-{offset}")).unwrap();
            let color = [(10 + offset * 17) as u8, 20, 30];
            styles.push(CalendarStyleView {
                key: CalendarCollectionKey::Google(GoogleCalendarKey::new(
                    google_account.clone(),
                    calendar_id.clone(),
                )),
                style: CalendarStyle::new(color, *thickness),
            });
            calendars.push(GoogleCalendarView {
                calendar_id,
                display_name: Some(format!("Google {offset}")),
                primary: false,
                selected: true,
                visible: true,
                week: Some(week),
                instances: Arc::from(vec![GoogleDatedInstance {
                    event_id: GoogleEventId::new(format!("t006-event-{offset}")).unwrap(),
                    title: format!("Google {offset}"),
                    location: None,
                    time: GoogleInstanceTime::Utc {
                        start: Utc.with_ymd_and_hms(2026, 12, 28, 6, 0, 0).single().unwrap(),
                        end: Utc.with_ymd_and_hms(2026, 12, 28, 7, 0, 0).single().unwrap(),
                    },
                    transparent: false,
                    tentative: false,
                }]),
                status: CollectionStatus::Ready,
                last_attempt_at: None,
                last_success_at: None,
                last_success_age: None,
                error: None,
                next_attempt_at: None,
            });
        }
        let google_accounts = if calendars.is_empty() {
            Vec::new()
        } else {
            vec![GoogleAccountView {
                account: google_account,
                session: SessionGeneration::new(1),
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
            }]
        };

        CalendarView {
            version: 21,
            sampled_at: std::time::UNIX_EPOCH,
            zone: Some(zone.clone()),
            appearance: CalendarAppearance::default(),
            styles,
            appearance_receipt: None,
            profiles,
            google_accounts,
            notice: None,
        }
    }

    fn t006_expected_side(
        base: f32,
        thicknesses: &[u8],
        gap: u8,
        weekdays: WeekdaysPlacement,
    ) -> f32 {
        let n = thicknesses.len() as f32;
        let sum: f32 = thicknesses.iter().map(|t| f32::from(*t)).sum();
        let growth = sum + (n - 1.0).max(0.0) * f32::from(gap);
        let field = if weekdays == WeekdaysPlacement::Outside { 128.0 } else { 0.0 };
        base * (640.0 + 2.0 * growth + field) / 640.0
    }

    #[test]
    fn t006_mixed_ring_frame_geometry_holds_across_counts_gaps_thicknesses_scales_and_placements() {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let state = ring_state(ScheduleList::new(), UtcSource { local: local_time, utc });
        let monday = local_monday_of(&local_time).unwrap();
        let zone = moscow_calendar_zone(monday);
        let thickness_sets: [&[u8]; 4] = [&[], &[8], &[1, 8, 4, 5], &[1, 2, 3, 4, 5, 6, 7, 8, 1, 2, 3, 4]];
        for thicknesses in thickness_sets {
            let view = t006_mixed_view(&zone, thicknesses);
            for gap in [0u8, 2, 8] {
                for weekdays in [WeekdaysPlacement::Inside, WeekdaysPlacement::Outside] {
                    for base in [400.0_f32, 640.0, 800.0] {
                        let appearance = CalendarAppearance { gap, weekdays };
                        let prepared = prepare_view_with_appearance(
                            &state.renderer,
                            base,
                            state.source.as_ref(),
                            false,
                            &state.saved,
                            true,
                            &state.calendar_zone,
                            &MoscowZoneProbe,
                            Some(&view),
                            appearance,
                            None,
                        )
                        .unwrap();
                        let expected = t006_expected_side(base, thicknesses, gap, weekdays);
                        assert!(
                            (prepared.presentation.width as f32 - expected).abs() <= 1.0,
                            "n={} gap={gap} {weekdays:?} base={base}: got {} expected {expected}",
                            thicknesses.len(),
                            prepared.presentation.width,
                        );
                        assert_eq!(prepared.presentation.width, prepared.presentation.height);
                        assert_eq!(prepared.layout.gap, gap);
                        assert_eq!(prepared.layout.weekdays, weekdays.paper());
                        assert!((prepared.layout.scale - base / 640.0).abs() < 1e-4);

                        // Constant centre and the pointer following the edge.
                        let center = prepared.layout.center;
                        assert!((center.x * 2.0 - expected).abs() < 0.01);
                        assert!((center.y * 2.0 - expected).abs() < 0.01);
                        let tip = prepared.layout.pointer.tip;
                        let distance = ((tip.x - center.x).powi(2) + (tip.y - center.y).powi(2)).sqrt();
                        assert!(
                            (distance - prepared.layout.pointer_tip_radius).abs() < 0.01,
                            "pointer tip must sit at pointer_tip_radius"
                        );
                        assert_eq!(prepared.layout.pointer.segments.len(), 2);

                        // One shared stack: every mixed ring is a Paper band with
                        // its own thickness and the layer index matches the projection.
                        let projection = prepared.calendar.as_ref().expect("calendar projection");
                        assert_eq!(projection.layers.len(), thicknesses.len());
                        assert_eq!(projection.local_layer_count, 0);
                        for (index, thickness) in thicknesses.iter().enumerate() {
                            let layer = &projection.layers[index];
                            assert_eq!(layer.layer_index, index);
                            assert_eq!(layer.ring.thickness, *thickness);
                            let band = prepared.layout.band_for_layer(index).expect("paper band");
                            assert!(
                                (band.thickness - f32::from(*thickness) * base / 640.0).abs() < 0.01
                            );
                            assert_eq!(band.layer_index, index);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn t006_hidden_middle_disabled_and_empty_rings_take_no_space_in_the_one_stack() {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let state = ring_state(ScheduleList::new(), UtcSource { local: local_time, utc });
        let monday = local_monday_of(&local_time).unwrap();
        let zone = moscow_calendar_zone(monday);
        let view = t006_mixed_view(&zone, &[2, 4, 6, 8]);
        let preparation = |view: &CalendarView, show_week_arc: bool| {
            prepare_view_with_appearance(
                &state.renderer,
                640.0,
                state.source.as_ref(),
                false,
                &state.saved,
                show_week_arc,
                &state.calendar_zone,
                &MoscowZoneProbe,
                Some(view),
                CalendarAppearance { gap: 2, weekdays: WeekdaysPlacement::Inside },
                None,
            )
            .unwrap()
        };

        let all = preparation(&view, true);
        assert_eq!(all.calendar.as_ref().unwrap().layers.len(), 4);
        assert_eq!(all.presentation.width, 692);
        assert_eq!(all.calendar.as_ref().unwrap().layers.iter().map(|l| l.layer_index).collect::<Vec<_>>(), vec![0, 1, 2, 3]);

        // Hiding the middle ring closes the stack: no hole, no leftover gap.
        let mut hidden = view.clone();
        hidden.profiles[0].collections[1].visible = false;
        let hidden_ready = preparation(&hidden, true);
        let hidden_projection = hidden_ready.calendar.as_ref().unwrap();
        assert_eq!(hidden_projection.layers.len(), 3);
        assert_eq!(hidden_projection.layers.iter().map(|l| l.layer_index).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert!(hidden_projection.layers.iter().all(|layer| layer.id.yandex_calendar().map_or(true, |href| !href.as_str().contains("/ring1/"))));
        assert_eq!(hidden_ready.presentation.width, 680);
        assert!(hidden_ready.layout.band_for_layer(3).is_none());
        // Hiding the middle Google ring of the same shared stack behaves the
        // same way: remaining rings are adjacent, no separator is left.
        let mut hidden_google = view.clone();
        hidden_google.google_accounts[0].calendars[0].visible = false;
        let hidden_google_ready = preparation(&hidden_google, true);
        assert_eq!(hidden_google_ready.calendar.as_ref().unwrap().layers.len(), 3);
        assert_eq!(hidden_google_ready.presentation.width, 676);

        // Disabled (unsubscribed) and empty rings take no layer slot or space.
        let mut reduced = view.clone();
        reduced.profiles[0].collections[0].selected = false;
        reduced.google_accounts[0].calendars[1].instances = Arc::from(Vec::new());
        let reduced_ready = preparation(&reduced, true);
        let reduced_projection = reduced_ready.calendar.as_ref().unwrap();
        assert_eq!(reduced_projection.layers.len(), 2);
        assert_eq!(reduced_ready.presentation.width, 664);

        // The red week arc is independent of the ring stack: toggling it leaves
        // size, centre, pointer and bars intact and changes pixels only by arc.
        let off = preparation(&view, false);
        assert_eq!(off.presentation.width, all.presentation.width);
        assert_eq!(off.layout.center, all.layout.center);
        assert_eq!(off.layout.pointer, all.layout.pointer);
        assert_eq!(off.layout.rings, all.layout.rings);
        assert_eq!(off.layout.pointer_tip_radius, all.layout.pointer_tip_radius);
        assert_ne!(off.presentation.bgra, all.presentation.bgra);
    }

    #[test]
    fn t006_overflow_keeps_the_previous_admissible_frame_and_revoked_google_data_stays_hidden() {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let mut state = ring_state(ScheduleList::new(), UtcSource { local: local_time, utc });
        let monday = local_monday_of(&local_time).unwrap();
        let zone = moscow_calendar_zone(monday);
        let view = t006_mixed_view(&zone, &[3, 5]);
        let appearance = CalendarAppearance { gap: 2, weekdays: WeekdaysPlacement::Inside };
        let prepared = prepare_view_with_appearance(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            true,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&view),
            appearance,
            None,
        )
        .unwrap();
        assert_eq!(prepared.calendar.as_ref().unwrap().layers.len(), 2);
        state.adopt_view(prepared);
        assert!(state.calendar_surface_at_risk());
        assert_eq!(state.displayed_calendar().unwrap().layers.len(), 2);
        let good_width = state.frame.as_ref().unwrap().presentation.width;

        // A revoked Google account: even if a synthetic view still carried
        // instances, the projection's admission gate hides them at once.
        let mut revoked = view.clone();
        revoked.google_accounts[0].auth_state = GoogleAuthState::LoginRequired;
        let after_revoke = prepare_view_with_appearance(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            true,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&revoked),
            appearance,
            None,
        )
        .unwrap();
        assert_eq!(after_revoke.calendar.as_ref().unwrap().layers.len(), 1);
        assert!(after_revoke.calendar.as_ref().unwrap().layers.iter().all(|layer| layer.id.provider() == crate::calendar_sync::identity::CalendarProvider::Yandex));
        assert!(after_revoke.calendar.as_ref().unwrap().instances.iter().all(|i| i.event.title != "Google 1"));

        // Overflow: the candidate cannot be rendered. The working frame and the
        // working diameter stay exactly as they were; nothing is partially adopted.
        let huge_thicknesses = vec![8u8; 500];
        let huge = t006_mixed_view(&zone, &huge_thicknesses);
        let overflow_appearance = CalendarAppearance { gap: 8, weekdays: WeekdaysPlacement::Inside };
        let refused = prepare_view_with_appearance(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            true,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&huge),
            overflow_appearance,
            None,
        );
        assert!(refused.is_err(), "500 thick rings must overflow the frame limit");
        assert_eq!(state.frame.as_ref().unwrap().presentation.width, good_width);
        assert_eq!(state.displayed_calendar().unwrap().layers.len(), 2);
        assert_eq!(state.diameter_logical_px, 640.0);
        assert!(state.calendar_surface_at_risk());

        // The safe fallback after the overflowed revoked candidate is a frame
        // without any calendar layer: the old (now revoked) Google ring cannot
        // stay on screen through the failed frame.
        let safe = state.prepare_safe_view().expect("safe frame without calendar");
        assert!(safe.calendar.is_none());
        assert!(safe.layout.rings.is_empty());
        assert_eq!(safe.presentation.width, 640);
        state.adopt_view(safe);
        assert!(state.displayed_calendar().is_none());
        assert!(state.displayed_band(0).is_none());
        assert!(state.displayed_band(1).is_none());
    }

    // ---- C-CALENDAR-RING-EDITOR: rings dialog calendar appearance -----------

    fn rings_test_zone() -> CalendarZone {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        moscow_calendar_zone(local_monday_of(&local_time).unwrap())
    }

    #[test]
    fn rings_calendar_update_changes_only_style_and_gets_a_fresh_request_id() {
        let zone = rings_test_zone();
        let view = t006_mixed_view(&zone, &[2, 4]);
        let mut draft = CalendarAppearanceDraft::from_view(&view);
        // No change -> no update (and no request id is spent).
        assert!(prepare_calendar_appearance_update(&draft, &view)
            .unwrap()
            .is_none());

        draft.collections[0].style = CalendarStyle::new([1, 2, 3], 8);
        let update = prepare_calendar_appearance_update(&draft, &view)
            .unwrap()
            .unwrap();
        assert_eq!(update.collections.len(), 1);
        assert!(update.google_collections.is_empty());
        assert_eq!(update.appearance, view.appearance);
        assert_eq!(
            update.collections[0].visible,
            view.profiles[0].collections[0].visible
        );
        assert_eq!(update.collections[0].style, CalendarStyle::new([1, 2, 3], 8));
        assert!(update.request > 0);

        let again = prepare_calendar_appearance_update(&draft, &view)
            .unwrap()
            .unwrap();
        assert_ne!(again.request, update.request, "each save needs a fresh id");

        draft.google_collections[0].style = CalendarStyle::new([9, 8, 7], 5);
        let mixed = prepare_calendar_appearance_update(&draft, &view)
            .unwrap()
            .unwrap();
        assert_eq!(mixed.collections.len(), 1);
        assert_eq!(mixed.google_collections.len(), 1);
        assert_eq!(
            mixed.google_collections[0].visible,
            view.google_accounts[0].calendars[0].visible
        );
        assert_eq!(
            mixed.google_collections[0].style,
            CalendarStyle::new([9, 8, 7], 5)
        );
        assert_eq!(mixed.appearance, view.appearance);
        // A style-only update never changes visibility of the saved view.
        assert!(view.profiles[0].collections[0].visible);
        assert!(view.google_accounts[0].calendars[0].visible);
    }

    #[test]
    fn rings_calendar_update_accepts_visibility_and_shared_appearance_edits() {
        let zone = rings_test_zone();
        let view = t006_mixed_view(&zone, &[2, 4]);
        // T-005: gap / weekdays moved into «Расписания…» and must save through
        // the same atomic AppearanceUpdate even with no collection change.
        let mut draft = CalendarAppearanceDraft::from_view(&view);
        draft.appearance.gap = 5;
        draft.appearance.weekdays = crate::calendar_sync::appearance::WeekdaysPlacement::Outside;
        let update = prepare_calendar_appearance_update(&draft, &view)
            .unwrap()
            .expect("shared appearance-only edit is a real update");
        assert_eq!(update.appearance, draft.appearance);
        assert!(update.has_no_collection_changes());
        assert!(update.request != 0);
        // Clean draft: nothing to save.
        assert!(prepare_calendar_appearance_update(&CalendarAppearanceDraft::from_view(&view), &view)
            .unwrap()
            .is_none());

        // Per-calendar visibility (checkbox) is a normal appearance edit now.
        let mut draft = CalendarAppearanceDraft::from_view(&view);
        draft.collections[0].visible = false;
        let update = prepare_calendar_appearance_update(&draft, &view).unwrap().unwrap();
        assert_eq!(update.collections.len(), 1);
        assert!(!update.collections[0].visible);
        assert_eq!(update.collections[0].style, draft.collections[0].style);

        let mut draft = CalendarAppearanceDraft::from_view(&view);
        draft.google_collections[0].visible = false;
        let update = prepare_calendar_appearance_update(&draft, &view).unwrap().unwrap();
        assert_eq!(update.google_collections.len(), 1);
        assert!(!update.google_collections[0].visible);
    }

    #[test]
    fn rings_calendar_update_reports_a_stale_google_session_instead_of_silent_success() {
        let zone = rings_test_zone();
        let view = t006_mixed_view(&zone, &[2, 4]);
        let mut draft = CalendarAppearanceDraft::from_view(&view);
        draft.google_collections[0].style = CalendarStyle::new([1, 2, 3], 8);
        assert!(prepare_calendar_appearance_update(&draft, &view)
            .unwrap()
            .is_some());

        // Same account/calendar key, new live session generation: build_update
        // would skip the stale target; the refusal must reach the user.
        let mut reconnected = view.clone();
        reconnected.google_accounts[0].session = SessionGeneration::new(2);
        let error = prepare_calendar_appearance_update(&draft, &reconnected).unwrap_err();
        assert!(error.contains("устарел"), "{error}");

        // Without an edited stale row there is nothing to write and no error.
        let unchanged = CalendarAppearanceDraft::from_view(&view);
        assert!(prepare_calendar_appearance_update(&unchanged, &reconnected)
            .unwrap()
            .is_none());
    }

    #[test]
    fn rings_calendar_receipt_confirms_only_its_own_request_and_can_be_an_error() {
        use crate::calendar_sync::appearance::AppearanceReceipt;
        let zone = rings_test_zone();
        let mut view = t006_mixed_view(&zone, &[2, 4]);
        assert_eq!(appearance_receipt_result(&view, 7), None);
        view.appearance_receipt = Some(AppearanceReceipt {
            request: 7,
            outcome: Ok(()),
        });
        assert_eq!(appearance_receipt_result(&view, 7), Some(Ok(())));
        assert_eq!(
            appearance_receipt_result(&view, 8),
            None,
            "another id is not ours"
        );
        view.appearance_receipt = Some(AppearanceReceipt {
            request: 8,
            outcome: Err("Сеанс Google устарел: обновите окно календарей.".to_owned()),
        });
        assert_eq!(
            appearance_receipt_result(&view, 8),
            Some(Err("Сеанс Google устарел: обновите окно календарей.".to_owned()))
        );
        assert_eq!(appearance_receipt_result(&view, 7), None);
    }

    #[test]
    fn rings_preview_prepares_and_installs_both_drafts_for_the_next_frames() {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let zone = rings_test_zone();
        let view = t006_mixed_view(&zone, &[2, 4]);
        let mut state = ring_state(deepseek_list(1), UtcSource { local: local_time, utc });
        state.calendar_view_override = Some(Arc::new(view.clone()));
        // Same verified zone as the fixture view, so its layers are admitted.
        let _ = state
            .calendar_zone
            .update(&MoscowZoneProbe, local_monday_of(&local_time).unwrap());

        let local = deepseek_list(2);
        let mut calendar = CalendarAppearanceDraft::from_view(&view);
        calendar.collections[0].style = CalendarStyle::new([1, 2, 3], 8);
        calendar.google_collections[0].style = CalendarStyle::new([4, 5, 6], 1);

        let prepared = prepare_rings_preview(&state, &local, Some(&calendar), &[]).unwrap();
        let expected_width = prepared.presentation.width;
        {
            let projection = prepared.calendar.as_ref().expect("calendar projection");
            assert_eq!(projection.layers.len(), 2);
            assert!(projection
                .layers
                .iter()
                .any(|layer| layer.ring.color == [1, 2, 3] && layer.ring.thickness == 8));
            assert!(projection
                .layers
                .iter()
                .any(|layer| layer.ring.color == [4, 5, 6] && layer.ring.thickness == 1));
        }
        state.adopt_rings_preview(&local, Some(&calendar), &[], prepared);
        assert_eq!(state.preview, Some(local.clone()));
        assert_eq!(state.calendar_appearance_draft, Some(calendar.clone()));

        // The next ordinary frame reads BOTH installed drafts explicitly.
        let next = state.prepare_view().unwrap();
        assert_eq!(next.presentation.width, expected_width);
        assert_eq!(next.calendar.as_ref().unwrap().layers.len(), 2);
        // The hover/DPI path uses the same installed calendar draft.
        let scaled = state.prepare_with_renderer(&state.renderer, 640.0).unwrap();
        assert_eq!(scaled.presentation.width, expected_width);
        assert!(scaled
            .calendar
            .as_ref()
            .unwrap()
            .layers
            .iter()
            .any(|layer| layer.ring.color == [1, 2, 3] && layer.ring.thickness == 8));
        assert!(scaled
            .calendar
            .as_ref()
            .unwrap()
            .layers
            .iter()
            .any(|layer| layer.ring.color == [4, 5, 6] && layer.ring.thickness == 1));
    }

    #[test]
    fn rings_preview_errors_install_neither_draft_and_keep_the_working_frame() {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let zone = rings_test_zone();
        let view = t006_mixed_view(&zone, &[2, 4]);
        let mut state = ring_state(deepseek_list(1), UtcSource { local: local_time, utc });
        state.calendar_view_override = Some(Arc::new(view.clone()));
        let _ = state
            .calendar_zone
            .update(&MoscowZoneProbe, local_monday_of(&local_time).unwrap());
        // A working baseline frame exists and must survive every failed preview.
        let baseline = state.prepare_view().unwrap();
        let baseline_width = baseline.presentation.width;
        state.adopt_view(baseline);
        WINDOW_STATE.with(|cell| *cell.borrow_mut() = Some(state));

        let local = deepseek_list(2);
        let mut calendar = CalendarAppearanceDraft::from_view(&view);
        calendar.collections[0].style = CalendarStyle::new([1, 2, 3], 8);

        // Validation failure: thickness 17 is refused, never clamped.
        let mut invalid = calendar.clone();
        invalid.google_collections[0].style.thickness = 17;
        let error =
            preview_rings_with_appearance(std::ptr::null_mut(), &local, Some(&invalid), None).unwrap_err();
        assert!(error.contains("толщина"), "{error}");

        WINDOW_STATE.with(|cell| {
            let borrow = cell.borrow();
            let state = borrow.as_ref().unwrap();
            assert!(state.preview.is_none());
            assert!(state.calendar_appearance_draft.is_none());
            assert_eq!(state.frame.as_ref().unwrap().width, baseline_width);
            assert_eq!(state.diameter_logical_px, 640.0);
        });

        // Timer failure (invalid HWND) after a successful prepare: neither
        // draft nor the frame is installed.
        let error =
            preview_rings_with_appearance(0xDEAD_BEEFusize as HWND, &local, Some(&calendar), None)
                .unwrap_err();
        assert!(error.contains("таймер"), "{error}");
        WINDOW_STATE.with(|cell| {
            let borrow = cell.borrow();
            let state = borrow.as_ref().unwrap();
            assert!(state.preview.is_none());
            assert!(state.calendar_appearance_draft.is_none());
            assert_eq!(state.frame.as_ref().unwrap().width, baseline_width);
        });
        WINDOW_STATE.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
    }

    #[test]
    fn rings_cancel_clears_both_drafts_and_the_saved_frame_comes_back() {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let zone = rings_test_zone();
        let view = t006_mixed_view(&zone, &[2, 4]);
        let mut state = ring_state(deepseek_list(1), UtcSource { local: local_time, utc });
        state.calendar_view_override = Some(Arc::new(view.clone()));
        let _ = state
            .calendar_zone
            .update(&MoscowZoneProbe, local_monday_of(&local_time).unwrap());
        let baseline = state.prepare_view().unwrap();
        let baseline_bytes = baseline.presentation.bgra.clone();
        state.adopt_view(baseline);

        let local = deepseek_list(2);
        let mut calendar = CalendarAppearanceDraft::from_view(&view);
        calendar.collections[0].style = CalendarStyle::new([1, 2, 3], 8);
        let preview = prepare_rings_preview(&state, &local, Some(&calendar), &[]).unwrap();
        assert_ne!(preview.presentation.bgra, baseline_bytes);
        state.adopt_rings_preview(&local, Some(&calendar), &[], preview);
        assert!(state.preview.is_some());
        assert!(state.calendar_appearance_draft.is_some());

        WINDOW_STATE.with(|cell| *cell.borrow_mut() = Some(state));
        // Exactly what the window does on Cancel/Esc/close (and after a
        // confirmed Apply): both preview drafts are dropped, then the saved
        // view is rebuilt for the next frame.
        let _ = with_state_mut(|state| state.cancel_preview());
        drop_calendar_appearance_preview();
        let restored = WINDOW_STATE.with(|cell| {
            let borrow = cell.borrow();
            borrow.as_ref().unwrap().prepare_view().unwrap()
        });
        assert_eq!(restored.presentation.bgra, baseline_bytes);
        WINDOW_STATE.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
    }


    #[test]
    fn commit_rings_if_changed_skips_an_unchanged_local_list() {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "w-clock-rings-nochange-{}-{unique}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let storage = Storage::in_dir(&dir);
        let mut state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        state.storage = Some(storage.clone());
        WINDOW_STATE.with(|cell| *cell.borrow_mut() = Some(state));

        // The dialog's local draft still equals the saved list: the existing
        // save path is skipped entirely (no directory, lock or file is made).
        assert_eq!(
            commit_rings_if_changed(std::ptr::null_mut(), &ScheduleList::starter()),
            Ok(false)
        );
        assert!(!dir.exists(), "an unchanged list must not be written again");

        // A real change still goes through the existing validated local save.
        let changed = deepseek_list(2);
        assert_eq!(
            commit_rings_if_changed(std::ptr::null_mut(), &changed),
            Ok(true)
        );
        let saved = storage.load().unwrap().list;
        assert_eq!(saved, changed);
        WINDOW_STATE.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn rings_calendar_update_refuses_an_edited_style_after_its_calendar_or_profile_vanished() {
        let zone = rings_test_zone();
        let view = t006_mixed_view(&zone, &[2, 4]);
        let mut draft = CalendarAppearanceDraft::from_view(&view);
        draft.collections[0].style = CalendarStyle::new([7, 7, 7], 8);

        // The collection disappears from the fresh view while its profile stays.
        let mut gone_collection = view.clone();
        gone_collection.profiles[0].collections.clear();
        let error = prepare_calendar_appearance_update(&draft, &gone_collection).unwrap_err();
        assert!(error.contains("изменился"), "{error}");
        assert!(error.contains("Расписания"), "{error}");

        // The whole Yandex profile disappears (its collection with it).
        let mut gone_profile = view.clone();
        gone_profile.profiles.clear();
        let error = prepare_calendar_appearance_update(&draft, &gone_profile).unwrap_err();
        assert!(error.contains("изменился"), "{error}");

        // The same login reconnects with another ProfileId: same key/principal
        // and href, but another live identity for build_update and style_for.
        let mut store = CalendarStore::new(Arc::new(NeverTransport));
        store
            .login(Credentials::new("other@example.test", "fixture-password").unwrap());
        let other_id = store
            .login(Credentials::new("alice@example.test", "fixture-password").unwrap());
        assert_ne!(Some(other_id), view.profiles[0].profile);
        let mut reconnected = view.clone();
        reconnected.profiles[0].profile = Some(other_id);
        let error = prepare_calendar_appearance_update(&draft, &reconnected).unwrap_err();
        assert!(error.contains("изменился"), "{error}");

        // A Google calendar vanishes from an otherwise same fresh view.
        let mut google_draft = CalendarAppearanceDraft::from_view(&view);
        google_draft.google_collections[0].style = CalendarStyle::new([9, 9, 9], 5);
        let mut gone_google = view.clone();
        gone_google.google_accounts[0].calendars.clear();
        let error = prepare_calendar_appearance_update(&google_draft, &gone_google).unwrap_err();
        assert!(error.contains("изменился"), "{error}");

        // The whole Google account vanishes.
        let mut gone_account = view.clone();
        gone_account.google_accounts.clear();
        let error = prepare_calendar_appearance_update(&google_draft, &gone_account).unwrap_err();
        assert!(
            error.contains("изменился") || error.contains("устарел"),
            "{error}"
        );
    }


    // ---- C-CALENDAR-CLICK-DETAILS: pinned click tooltip ----------------------

    fn pin_frame_state(
        local_time: LocalDateTime,
        utc: i64,
        view: &CalendarView,
    ) -> ShellState {
        let mut state = ring_state(
            ScheduleList::starter(),
            UtcSource { local: local_time, utc },
        );
        let prepared = prepare_view_with(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(view),
        )
        .unwrap();
        state.adopt_view(prepared);
        state
    }

    fn pin_point_on_band(state: &ShellState, layer_index: usize, dial_second: u32) -> (f32, f32) {
        let frame = state.frame.as_ref().unwrap();
        let band = frame.layout.band_for_layer(layer_index).unwrap();
        let angle = crate::calendar_sync::projection::angle_deg_at_dial_second(dial_second).unwrap();
        let point = paper::Point::from_polar(frame.layout.center, band.centerline_radius, angle);
        (point.x, point.y)
    }

    fn pin_two_event_view(zone: &crate::calendar_sync::zone::CalendarZone) -> CalendarView {
        let id = calendar_test_profile_id();
        let mut view = calendar_view_fixture(7, zone, id, true, true);
        let snapshot = view.profiles[0].collections[0].snapshot.as_mut().unwrap();
        let mut events: Vec<CalendarEvent> = snapshot.events.iter().cloned().collect();
        let mut second = calendar_event_fixture();
        second.uid = "fixture-event-2".to_owned();
        second.title = "Вторая встреча".to_owned();
        second.start = Utc.with_ymd_and_hms(2026, 12, 28, 12, 0, 0).single().unwrap();
        second.end = Utc.with_ymd_and_hms(2026, 12, 28, 13, 0, 0).single().unwrap();
        events.push(second);
        snapshot.events = Arc::from(events);
        view
    }

    #[test]
    fn pinned_calendar_tooltip_ignores_hover_and_mouseleave_until_explicitly_closed() {
        use TooltipRefreshPlan::*;
        // A pinned card is never replaced or hidden by the pointer path, whether
        // the pointer is over the list or has left everything.
        for over_tooltip in [false, true] {
            assert_eq!(
                tooltip_refresh_plan(true, true, true, false, over_tooltip),
                Nothing
            );
            assert_eq!(
                tooltip_refresh_plan(true, true, true, true, over_tooltip),
                FromAnchor,
                "a frame change / timer tick rebuilds the SAME anchor, never hover"
            );
        }
        // Not-ready (minimized/hidden/fatal/no frame) always hides, even pinned.
        assert_eq!(tooltip_refresh_plan(false, true, true, true, true), Hide);
        assert_eq!(tooltip_refresh_plan(false, true, true, false, false), Hide);
        // Ordinary hover without a pin is unchanged.
        assert_eq!(tooltip_refresh_plan(true, false, true, false, true), Nothing);
        assert_eq!(tooltip_refresh_plan(true, false, true, true, true), FromAnchor);
        assert_eq!(tooltip_refresh_plan(true, false, true, false, false), Hover);
        assert_eq!(tooltip_refresh_plan(true, false, false, true, false), Hover);

        // Mouse leave: a pinned card survives anywhere; a hover hides only
        // after the pointer left both the clock and the visible list.
        assert!(!tooltip_mouseleave_hides(true, false));
        assert!(!tooltip_mouseleave_hides(true, true));
        assert!(!tooltip_mouseleave_hides(false, true));
        assert!(tooltip_mouseleave_hides(false, false));
    }

    #[test]
    fn click_target_tooltip_is_built_from_the_displayed_frame_and_switches_anchor_without_stale_scroll() {
        let local_time = local(2026, 12, 28, 9, 30, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 6, 30);
        let zone = moscow_calendar_zone(local_monday_of(&local_time).unwrap());
        let view = pin_two_event_view(&zone);
        let mut state = pin_frame_state(local_time, utc, &view);
        let frame = state.frame.as_ref().expect("adopted frame");
        let projection = frame.calendar.as_deref().expect("calendar projection");
        assert_eq!(projection.instances.len(), 2);
        let layer_id = projection.layers[0].id.clone();
        let layer_index = projection.layers[0].layer_index;
        let dial_of = |title: &str| -> u32 {
            let instance = projection
                .instances
                .iter()
                .find(|instance| instance.event.title == title)
                .expect("fixture instance");
            instance.spans[0].start_second + 60
        };
        let first_dial = dial_of("Встреча");
        let second_dial = dial_of("Вторая встреча");
        assert_ne!(first_dial, second_dial);

        // The click point is used exactly as WM_LBUTTONDOWN lparam would be:
        // physical client coordinates of the displayed frame.
        let (x, y) = pin_point_on_band(&state, layer_index, first_dial);
        let first = tooltip_at_point_build(&state, x, y).expect("active event under the click");
        assert_eq!(first.anchor, layer_id);
        assert_eq!(first.dial_second, first_dial);
        assert!(!first.same_anchor, "nothing was pinned yet");
        assert_eq!(first.scroll, 0);
        assert_eq!(first.content.matches.len(), 1);
        assert_eq!(first.content.matches[0].title, "Встреча");
        let text = first.content.text(0);
        assert!(text.contains("Встречи на это время"), "{text}");
        assert!(text.contains("Встреча"), "{text}");
        assert!(text.contains("Встреча") && first.content.matches[0].countdown.is_some(),
            "an event still running shows its countdown: {text}");

        // Re-clicking the SAME anchor keeps the scroll (the card is just pinned).
        state.calendar_tooltip_visible = true;
        state.calendar_tooltip_anchor = Some(layer_id.clone());
        state.calendar_tooltip_second = Some(first_dial);
        state.calendar_tooltip_scroll = 2;
        let same = tooltip_at_point_build(&state, x, y).unwrap();
        assert!(same.same_anchor);
        assert_eq!(same.scroll, 2);

        // Clicking another active event switches to it: same layer identity but
        // another dial second is NOT the same anchor and starts at scroll 0.
        let (x2, y2) = pin_point_on_band(&state, layer_index, second_dial);
        let other = tooltip_at_point_build(&state, x2, y2).expect("second event target");
        assert_eq!(other.anchor, layer_id);
        assert_eq!(other.dial_second, second_dial);
        assert_eq!(other.content.matches[0].title, "Вторая встреча");
        assert!(!other.same_anchor);
        assert_eq!(other.scroll, 0);
        // ... and after that anchor was installed, clicking the first event is a
        // switch again (anchor = layer identity + dial second).
        state.calendar_tooltip_second = Some(second_dial);
        let back = tooltip_at_point_build(&state, x, y).unwrap();
        assert_eq!(back.dial_second, first_dial);
        assert!(!back.same_anchor);
        assert_eq!(back.scroll, 0);

        // Empty places do not yield a tooltip target -> the old drag path.
        let centre = frame.layout.center;
        assert!(tooltip_at_point_build(&state, centre.x, centre.y).is_none());
        let (gx, gy) = pin_point_on_band(&state, layer_index, 0);
        assert!(
            tooltip_at_point_build(&state, gx, gy).is_none(),
            "an angle with no active event has no build_tooltip Some"
        );
        // A point on the local schedule band is not a calendar target.
        if let Some(local_band) = frame.layout.band_for_layer(0) {
            let angle = crate::calendar_sync::projection::angle_deg_at_dial_second(first_dial).unwrap();
            let point = paper::Point::from_polar(frame.layout.center, local_band.centerline_radius, angle);
            assert!(
                tooltip_at_point_build(&state, point.x, point.y).is_none(),
                "a local schedule band never selects a calendar event"
            );
        }
    }

    #[test]
    fn pinned_anchor_rebuild_follows_identity_and_vanishes_with_the_layer_or_week() {
        let local_time = local(2026, 12, 28, 9, 30, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 6, 30);
        let monday = local_monday_of(&local_time).unwrap();
        let zone = moscow_calendar_zone(monday);
        let id = calendar_test_profile_id();
        let view = calendar_view_fixture(7, &zone, id, true, true);
        let mut state = pin_frame_state(local_time, utc, &view);
        let frame = state.frame.as_ref().unwrap();
        let projection = frame.calendar.as_deref().unwrap();
        let layer_id = projection.layers[0].id.clone();
        let layer_index = projection.layers[0].layer_index;
        let dial_second = projection.instances[0].spans[0].start_second + 60;
        let (x, y) = pin_point_on_band(&state, layer_index, dial_second);
        let built = tooltip_at_point_build(&state, x, y).unwrap();
        assert_eq!(built.anchor, layer_id);
        assert_eq!(built.dial_second, dial_second);

        // Simulate the pinned state: the anchor is the layer identity + second.
        state.calendar_tooltip_visible = true;
        state.calendar_tooltip_pinned = true;
        state.calendar_tooltip_anchor = Some(layer_id.clone());
        state.calendar_tooltip_second = Some(dial_second);
        let (content, anchor, second) = tooltip_from_anchor_build(&state).expect("same anchor in the same frame");
        assert_eq!(anchor, layer_id);
        assert_eq!(second, dial_second);
        assert_eq!(content.matches[0].title, "Встреча");

        // A new week cannot reinterpret the old anchor: the displayed frame has
        // no calendar projection any more, so the anchored rebuild gives None
        // (the caller hides the card, it never shows the old name/time).
        let next_local = local(2027, 1, 4, 9, 30, 0, 0);
        let next_utc = schedule_utc_minute(2027, 1, 4, 6, 30);
        state.source = Box::new(UtcSource { local: next_local, utc: next_utc });
        let next_prepared = prepare_view_with(
            &state.renderer,
            640.0,
            state.source.as_ref(),
            false,
            &state.saved,
            state.show_week_arc,
            &state.calendar_zone,
            &MoscowZoneProbe,
            Some(&view),
        )
        .unwrap();
        assert!(next_prepared.calendar.is_none());
        state.adopt_view(next_prepared);
        assert!(tooltip_from_anchor_build(&state).is_none());
        assert!(tooltip_at_point_build(&state, x, y).is_none());

        // A revoked (401) view removes the calendar layer: the old anchor must
        // not survive in the current frame.
        let mut revoked_state = pin_frame_state(local_time, utc, &view);
        revoked_state.calendar_tooltip_visible = true;
        revoked_state.calendar_tooltip_pinned = true;
        revoked_state.calendar_tooltip_anchor = Some(layer_id.clone());
        revoked_state.calendar_tooltip_second = Some(dial_second);
        let revoked = calendar_view_fixture(8, &zone, id, false, true);
        let revoked_prepared = prepare_view_with(
            &revoked_state.renderer,
            640.0,
            revoked_state.source.as_ref(),
            false,
            &revoked_state.saved,
            revoked_state.show_week_arc,
            &revoked_state.calendar_zone,
            &MoscowZoneProbe,
            Some(&revoked),
        )
        .unwrap();
        assert!(revoked_prepared.calendar.as_deref().is_some_and(|p| p.layers.is_empty()));
        revoked_state.adopt_view(revoked_prepared);
        assert!(
            tooltip_from_anchor_build(&revoked_state).is_none(),
            "the revoked layer's old tooltip must not be rebuilt"
        );
    }

    #[test]
    fn hiding_or_destroying_the_tooltip_clears_the_pin_and_restores_the_hover_rule() {
        let local_time = local(2026, 12, 28, 9, 30, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 6, 30);
        let zone = moscow_calendar_zone(local_monday_of(&local_time).unwrap());
        let id = calendar_test_profile_id();
        let view = calendar_view_fixture(7, &zone, id, true, true);
        let mut state = pin_frame_state(local_time, utc, &view);
        let projection = state.frame.as_ref().unwrap().calendar.as_deref().unwrap();
        state.calendar_tooltip_visible = true;
        state.calendar_tooltip_pinned = true;
        state.calendar_tooltip_anchor = Some(projection.layers[0].id.clone());
        state.calendar_tooltip_second = Some(projection.instances[0].spans[0].start_second + 60);
        state.calendar_tooltip_scroll = 1;
        WINDOW_STATE.with(|cell| *cell.borrow_mut() = Some(state));

        // No HWND is needed for the pure state transition: the tooltip window is
        // null here, so hide only drops the card state (the real hide also
        // deactivates that one existing HWND).
        hide_calendar_tooltip(std::ptr::null_mut());
        WINDOW_STATE.with(|cell| {
            let borrow = cell.borrow();
            let state = borrow.as_ref().unwrap();
            assert!(!state.calendar_tooltip_pinned, "hide clears the pin");
            assert!(!state.calendar_tooltip_visible);
            assert!(state.calendar_tooltip_content.is_none());
            assert!(state.calendar_tooltip_anchor.is_none());
            assert!(state.calendar_tooltip_second.is_none());
            assert_eq!(state.calendar_tooltip_scroll, 0);
            // After unpin the ordinary hover rules are in charge again.
            assert!(tooltip_mouseleave_hides(false, false));
            assert_eq!(tooltip_refresh_plan(true, false, false, false, false), TooltipRefreshPlan::Hover);
        });

        // Destroy (window close path) also clears a leftover pin.
        WINDOW_STATE.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let state = borrow.as_mut().unwrap();
            state.calendar_tooltip_visible = true;
            state.calendar_tooltip_pinned = true;
        });
        destroy_calendar_tooltip();
        WINDOW_STATE.with(|cell| {
            let borrow = cell.borrow();
            assert!(!borrow.as_ref().unwrap().calendar_tooltip_pinned);
            assert!(!borrow.as_ref().unwrap().calendar_tooltip_visible);
        });
        WINDOW_STATE.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
    }


    // ---- C-UNIFIED-RING-CONTROLS: unified order, hit geometry, storage ----

    fn unified_order_state(view: &CalendarView) -> ShellState {
        let local_time = local(2026, 12, 28, 10, 0, 0, 0);
        let utc = schedule_utc_minute(2026, 12, 28, 7, 0);
        let mut state = ring_state(deepseek_list(2), UtcSource { local: local_time, utc });
        state.calendar_view_override = Some(Arc::new(view.clone()));
        let _ = state
            .calendar_zone
            .update(&MoscowZoneProbe, local_monday_of(&local_time).unwrap());
        state
    }

    #[test]
    fn unified_order_interleaves_local_and_calendar_layers_and_remaps_every_index() {
        let zone = rings_test_zone();
        let view = t006_mixed_view(&zone, &[2, 4]);
        let state = unified_order_state(&view);
        let draft = CalendarAppearanceDraft::from_view(&view);
        let locals = local_ring_order_tokens(&state.saved);
        let cals = calendar_draft_order_tokens(&draft);
        assert_eq!(locals.len(), 2);
        assert_eq!(cals.len(), 2);

        let baseline = prepare_rings_preview(&state, &state.saved, Some(&draft), &[]).unwrap();
        let baseline_projection = baseline.calendar.as_ref().expect("calendar projection");
        assert_eq!(baseline_projection.local_layer_count, 2);
        assert_eq!(baseline_projection.layers.len(), 2);
        let baseline_indices: Vec<usize> = baseline_projection.layers.iter().map(|l| l.layer_index).collect();
        assert_eq!(baseline_indices, vec![2, 3], "default: locals 0..2 then calendar layers");

        // Interleave: local0, calendar0 (Yandex), local1, calendar1 (Google).
        let order = vec![locals[0].clone(), cals[0].clone(), locals[1].clone(), cals[1].clone()];
        let prepared = prepare_rings_preview(&state, &state.saved, Some(&draft), &order).unwrap();
        let projection = prepared.calendar.as_ref().expect("calendar projection");
        assert_eq!(projection.local_layer_count, 2, "source local layer count is kept");
        let mut by_index: Vec<(usize, String)> = projection
            .layers
            .iter()
            .map(|layer| (layer.layer_index, calendar_layer_order_token(&view, &layer.id).unwrap()))
            .collect();
        by_index.sort_by_key(|(index, _)| *index);
        assert_eq!(by_index, vec![(1, cals[0].clone()), (3, cals[1].clone())]);
        assert!(projection.layers.iter().all(|layer| layer.layer_index == 1 || layer.layer_index == 3));
        assert!(projection.instances.iter().all(|instance| instance.layer_index == 1 || instance.layer_index == 3));
        let mut index_layers: Vec<usize> = projection.index.layers.iter().map(|l| l.layer_index).collect();
        index_layers.sort_unstable();
        assert_eq!(index_layers, vec![1, 3]);
        for index in 0..4 {
            assert!(prepared.layout.band_for_layer(index).is_some(), "band {index} exists after remap");
        }

        // Hit-test/tooltip use the new indices: a point on the band of layer 1
        // resolves to layer 1, not to its old default index 2.
        let index_layer = projection.index.layers.iter().find(|l| l.layer_index == 1).expect("index layer 1");
        let dial = index_layer.spans[0].start_second + 60;
        let angle = crate::calendar_sync::projection::angle_deg_at_dial_second(dial).unwrap();
        let band = prepared.layout.band_for_layer(1).unwrap();
        let point = paper::Point::from_polar(prepared.layout.center, band.centerline_radius, angle);
        let target = tooltip::target_at_physical(&prepared.layout, prepared.presentation.width, projection, point.x, point.y)
            .expect("band point resolves through the remapped projection");
        assert_eq!(target.layer_index, 1);

        // And the old default index 2 is a LOCAL band now: no calendar target.
        let band2 = prepared.layout.band_for_layer(2).unwrap();
        let point2 = paper::Point::from_polar(prepared.layout.center, band2.centerline_radius, angle);
        let target2 = tooltip::target_at_physical(&prepared.layout, prepared.presentation.width, projection, point2.x, point2.y);
        assert!(target2.is_none() || target2.unwrap().layer_index != 2, "layer 2 is local after interleave");
    }

    #[test]
    fn unified_order_reconciliation_ignores_stale_tokens_and_appends_new_ones() {
        let zone = rings_test_zone();
        let view = t006_mixed_view(&zone, &[2, 4]);
        let list = deepseek_list(2);
        let draft = CalendarAppearanceDraft::from_view(&view);
        let locals = local_ring_order_tokens(&list);
        let cals = calendar_draft_order_tokens(&draft);

        let requested = vec!["stale-token".to_owned(), cals[1].clone(), locals[1].clone()];
        let normalized = rings_dialog::normalize_ring_order(&list, Some(&draft), &requested);
        assert_eq!(
            normalized,
            vec![cals[1].clone(), locals[1].clone(), locals[0].clone(), cals[0].clone()],
            "stale is ignored; leftovers follow in default order"
        );
        assert_eq!(
            rings_dialog::ordered_rows(&list, Some(&draft), &normalized),
            vec![
                rings_dialog::RingSelection::Google(0),
                rings_dialog::RingSelection::Local(1),
                rings_dialog::RingSelection::Local(0),
                rings_dialog::RingSelection::Yandex(0),
            ]
        );
        assert_eq!(rings_dialog::ordered_rows(&list, Some(&draft), &[]), vec![
            rings_dialog::RingSelection::Local(0), rings_dialog::RingSelection::Local(1),
            rings_dialog::RingSelection::Yandex(0), rings_dialog::RingSelection::Google(0),
        ]);
        // Removing a ring (stale token) keeps the rest of the order intact.
        let mut fewer = list.clone();
        fewer.remove(0);
        let after_delete = rings_dialog::normalize_ring_order(&fewer, Some(&draft), &normalized);
        assert_eq!(after_delete, vec![
            cals[1].clone(), locals[1].clone(), cals[0].clone()
        ]);
        assert_eq!(
            rings_dialog::ordered_rows(&fewer, Some(&draft), &after_delete),
            vec![rings_dialog::RingSelection::Google(0), rings_dialog::RingSelection::Local(0), rings_dialog::RingSelection::Yandex(0)],
            "the surviving local is the same schedule; index changed by remove"
        );
    }

    #[test]
    fn hidden_local_is_skipped_without_confusing_the_order_and_countdown_follows_the_ring() {
        let zone = rings_test_zone();
        let view = t006_mixed_view(&zone, &[2, 4]);
        let mut state = unified_order_state(&view);
        let draft = CalendarAppearanceDraft::from_view(&view);
        let locals = local_ring_order_tokens(&state.saved);
        let cals = calendar_draft_order_tokens(&draft);
        state.saved.set_visible(0, false);
        // Put Google above the visible local, then the hidden token is ignored.
        let order = vec![cals[1].clone(), locals[0].clone(), cals[0].clone(), locals[1].clone()];
        let prepared = prepare_rings_preview(&state, &state.saved, Some(&draft), &order).unwrap();
        let projection = prepared.calendar.as_ref().unwrap();
        let mut by_index: Vec<(usize, String)> = projection
            .layers
            .iter()
            .map(|layer| (layer.layer_index, calendar_layer_order_token(&view, &layer.id).unwrap()))
            .collect();
        by_index.sort_by_key(|(index, _)| *index);
        // 3 visible layers: google layer 0, yandex layer 1, visible local layer 2.
        assert_eq!(by_index, vec![(0, cals[1].clone()), (1, cals[0].clone())]);
        assert!(prepared.layout.band_for_layer(2).is_some());

        // Countdown follows its own schedule when local rows are reordered.
        let mut list = deepseek_list(2);
        list.set_countdown(Some(0)).unwrap();
        let rows = vec![rings_dialog::RingSelection::Yandex(0), rings_dialog::RingSelection::Local(1), rings_dialog::RingSelection::Local(0)];
        let reordered = rings_dialog::reorder_local_list_for_rows(&list, &rows);
        assert_eq!(reordered.rings[0].schedule.name, list.rings[1].schedule.name);
        assert_eq!(reordered.rings[1].schedule.name, list.rings[0].schedule.name);
        assert_eq!(reordered.countdown, Some(1), "countdown stayed on the same schedule");
        assert_eq!(&reordered.rings[1], &list.rings[0]);
    }

    #[test]
    fn ring_order_round_trips_and_an_invalid_file_falls_back_safely_to_the_default() {
        let dir = std::env::temp_dir().join(format!("wclock-ring-order-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let storage = Storage::in_dir(&dir);
        assert_eq!(storage.load_ring_order().unwrap(), Vec::<String>::new());
        let order = vec!["l:abc".to_owned(), "y:def".to_owned(), "g:123".to_owned()];
        storage.save_ring_order(&order).unwrap();
        assert_eq!(storage.load_ring_order().unwrap(), order);
        std::fs::write(storage.ring_order_path(), b"{not json").unwrap();
        assert!(matches!(
            storage.load_ring_order(),
            Err(w_clock::storage::StorageError::InvalidRingOrder { .. })
        ));
        // Missing file (after removing the damaged one) is the old default order.
        let _ = std::fs::remove_file(storage.ring_order_path());
        assert_eq!(storage.load_ring_order().unwrap(), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_commits_the_ring_order_through_storage_and_state() {
        let dir = std::env::temp_dir().join(format!("wclock-order-commit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let storage = Storage::in_dir(&dir);
        let mut state = ring_state(ScheduleList::starter(), UtcSource { local: local(2026, 12, 28, 10, 0, 0, 0), utc: schedule_utc_minute(2026, 12, 28, 7, 0) });
        state.storage = Some(storage.clone());
        let order = vec!["l:one".to_owned(), "g:two".to_owned()];
        WINDOW_STATE.with(|cell| *cell.borrow_mut() = Some(state));
        assert!(commit_ring_order_if_changed(&order).unwrap());
        WINDOW_STATE.with(|cell| {
            let borrow = cell.borrow();
            let state = borrow.as_ref().unwrap();
            assert_eq!(state.ring_order, order);
            assert!(state.preview_ring_order.is_none());
        });
        assert_eq!(storage.load_ring_order().unwrap(), order);
        assert!(!commit_ring_order_if_changed(&order).unwrap(), "same order is a no-op");
        WINDOW_STATE.with(|cell| {
            *cell.borrow_mut() = None;
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn owner_drawn_ring_row_checkbox_hit_test_is_only_the_box_and_scrolls_away() {
        // 96 DPI: pad 4, check 16, gap 6, swatch 12; row height 24.
        assert_eq!(rings_dialog::ring_row_height(96), 24);
        assert_eq!(rings_dialog::ring_row_hit_test(96, 24, 0, 10, 10), rings_dialog::RingRowHit::Checkbox);
        assert_eq!(rings_dialog::ring_row_hit_test(96, 24, 0, 30, 10), rings_dialog::RingRowHit::Row);
        assert_eq!(rings_dialog::ring_row_hit_test(96, 24, 0, 60, 10), rings_dialog::RingRowHit::Row);
        assert_eq!(rings_dialog::ring_row_hit_test(96, 24, 0, 10, 24), rings_dialog::RingRowHit::Outside);
        assert_eq!(rings_dialog::ring_row_hit_test(96, 24, 20, 10, 10), rings_dialog::RingRowHit::Row, "scrolled checkbox moves away");
        // 144 DPI: the same logical geometry is scaled.
        assert_eq!(rings_dialog::ring_row_height(144), 36);
        assert_eq!(rings_dialog::ring_row_hit_test(144, 36, 0, 10, 10), rings_dialog::RingRowHit::Checkbox);
        assert_eq!(rings_dialog::ring_row_hit_test(144, 36, 0, 40, 10), rings_dialog::RingRowHit::Row);
    }

    #[test]
    fn owner_drawn_ring_row_face_comes_from_the_current_draft_and_is_absent_without_a_row() {
        let zone = rings_test_zone();
        let view = t006_mixed_view(&zone, &[2, 4]);
        let list = deepseek_list(2);
        let draft = CalendarAppearanceDraft::from_view(&view);
        let order = rings_dialog::normalize_ring_order(&list, Some(&draft), &[]);
        let (visible, color) = rings_dialog::ring_row_face(&list, Some(&draft), &order, 0).unwrap();
        assert!(visible);
        assert_eq!(format!("#{:02x}{:02x}{:02x}", color[0], color[1], color[2]), list.rings[0].color.to_ascii_lowercase());
        assert!(rings_dialog::ring_row_face(&list, Some(&draft), &order, 99).is_none(), "no false checkbox on a stale row");
        let (yandex_visible, _) = rings_dialog::ring_row_face(&list, Some(&draft), &order, 2).unwrap();
        assert!(yandex_visible);
        // No calendar draft: the calendar indices do not exist at all.
        assert!(rings_dialog::ring_row_face(&list, None, &rings_dialog::normalize_ring_order(&list, None, &[]), 2).is_none());
    }


    #[test]
    fn equal_content_local_rings_with_different_colours_move_and_survive_reload() {
        let mut list = ScheduleList::new();
        list.add(Schedule::deepseek()).unwrap();
        list.add(Schedule::deepseek()).unwrap();
        list.set_color(0, "#111111").unwrap();
        list.set_color(1, "#eeeeee").unwrap();
        list.set_thickness(0, 4).unwrap();
        list.set_thickness(1, 12).unwrap();
        list.set_countdown(None).unwrap();
        list.validate().unwrap();
        assert_eq!(list.rings[0].schedule, list.rings[1].schedule, "same schedule content");
        assert_ne!(list.rings[0].color, list.rings[1].color);
        let tokens = local_ring_order_tokens(&list);
        assert_eq!(tokens[0], tokens[1], "this is the duplicate-token case: colours do not hash");
        assert_eq!(list.rings[0].thickness, 4);
        assert_eq!(list.rings[1].thickness, 12);

        let zone = rings_test_zone();
        let view = t006_mixed_view(&zone, &[2, 4]);
        let draft = CalendarAppearanceDraft::from_view(&view);
        let cals = calendar_draft_order_tokens(&draft);
        let order0 = rings_dialog::normalize_ring_order(&list, Some(&draft), &[]);
        assert_eq!(order0.len(), 4);
        assert_eq!(order0[0], tokens[0]);
        assert_eq!(order0[1], tokens[1]);
        assert_eq!(order0[2], cals[0]);
        assert_eq!(order0[3], cals[1]);
        let rows0 = rings_dialog::ordered_rows(&list, Some(&draft), &order0);
        assert_eq!(rows0, vec![
            rings_dialog::RingSelection::Local(0),
            rings_dialog::RingSelection::Local(1),
            rings_dialog::RingSelection::Yandex(0),
            rings_dialog::RingSelection::Google(0),
        ]);

        // Move the SECOND equal-content ring up. An old token-only swap was a
        // no-op (both tokens equal); the concrete rows/list must now change.
        let (up_list, up_order, up_target) = rings_dialog::plan_ring_move(
            &list, Some(&draft), &order0, 1, -1,
        ).unwrap();
        assert_eq!(up_target, 0);
        assert_eq!(up_list.rings[0].color, "#eeeeee", "the moved ring is now top");
        assert_eq!(up_list.rings[0].thickness, 12);
        assert_eq!(up_list.rings[1].color, "#111111");
        assert_eq!(up_list.rings[1].thickness, 4);
        assert_eq!(up_list.countdown, None, "countdown stays on no ring");
        assert_eq!(up_order, order0, "equal tokens cannot show the swap; the list order does");
        assert_eq!(rings_dialog::ordered_rows(&up_list, Some(&draft), &up_order)[0],
            rings_dialog::RingSelection::Local(0));

        // Move it down again: comes back to the original list.
        let (back_list, back_order, back_target) = rings_dialog::plan_ring_move(
            &up_list, Some(&draft), &up_order, up_target, 1,
        ).unwrap();
        assert_eq!(back_target, 1);
        assert_eq!(back_list.rings[0].color, "#111111");
        assert_eq!(back_list.rings[1].color, "#eeeeee");
        assert_eq!(back_order, order0);

        // Apply/reload simulation: JSON round-trip of the saved list and the
        // saved order; the swapped local order must survive it in the frame.
        let saved_list: ScheduleList =
            serde_json::from_str(&serde_json::to_string(&up_list).unwrap()).unwrap();
        let saved_order: Vec<String> =
            serde_json::from_str(&serde_json::to_string(&up_order).unwrap()).unwrap();
        assert_eq!(saved_list.rings[0].color, "#eeeeee");
        let mut state = unified_order_state(&view);
        state.saved = saved_list.clone();
        let prepared = prepare_rings_preview(&state, &saved_list, Some(&draft), &saved_order).unwrap();
        assert_eq!(prepared.layout.rings[0].color, [0xee, 0xee, 0xee],
            "after Apply/reload the moved local ring is still the outermost layer");
        assert_eq!(prepared.layout.rings[1].color, [0x11, 0x11, 0x11]);

        // A local ring next to the equal-token pair can still cross the
        // calendar boundary: [L0, L1, Y, G] -> [L0, Y, L1, G] -> back.
        let (mixed_list, mixed_order, mixed_target) = rings_dialog::plan_ring_move(
            &list, Some(&draft), &order0, 1, 1,
        ).unwrap();
        assert_eq!(mixed_target, 2);
        assert_eq!(mixed_list.rings[0].color, "#111111");
        assert_eq!(mixed_list.rings[1].color, "#eeeeee");
        assert_eq!(mixed_order, vec![tokens[0].clone(), cals[0].clone(), tokens[1].clone(), cals[1].clone()]);
        assert_eq!(rings_dialog::ordered_rows(&mixed_list, Some(&draft), &mixed_order), vec![
            rings_dialog::RingSelection::Local(0),
            rings_dialog::RingSelection::Yandex(0),
            rings_dialog::RingSelection::Local(1),
            rings_dialog::RingSelection::Google(0),
        ]);
        // ... and the local ring now below the calendar can move back up.
        let (return_list, return_order, return_target) = rings_dialog::plan_ring_move(
            &mixed_list, Some(&draft), &mixed_order, 2, -1,
        ).unwrap();
        assert_eq!(return_target, 1);
        assert_eq!(return_list.rings[0].color, "#111111");
        assert_eq!(return_list.rings[1].color, "#eeeeee");
        assert_eq!(return_order, order0);
        // Calendar itself crosses the equal-token pair and back: [L0,Y,L1,G]
        // -> [Y,L0,L1,G]. Same tokens, concrete rows must still swap.
        let (cal_up_list, cal_up_order, cal_up_target) = rings_dialog::plan_ring_move(
            &mixed_list, Some(&draft), &mixed_order, 1, -1,
        ).unwrap();
        assert_eq!(cal_up_target, 0);
        assert_eq!(cal_up_list.rings[0].color, "#111111");
        assert_eq!(cal_up_list.rings[1].color, "#eeeeee");
        assert_eq!(cal_up_order, vec![cals[0].clone(), tokens[0].clone(), tokens[1].clone(), cals[1].clone()]);
        assert_eq!(rings_dialog::ordered_rows(&cal_up_list, Some(&draft), &cal_up_order), vec![
            rings_dialog::RingSelection::Yandex(0),
            rings_dialog::RingSelection::Local(0),
            rings_dialog::RingSelection::Local(1),
            rings_dialog::RingSelection::Google(0),
        ]);

        // Regression: different-content locals (distinct tokens) still swap
        // through the same explicit-row plan and their tokens change places.
        let distinct = deepseek_list(2);
        let distinct_tokens = local_ring_order_tokens(&distinct);
        assert_ne!(distinct_tokens[0], distinct_tokens[1]);
        let distinct_order = rings_dialog::normalize_ring_order(&distinct, Some(&draft), &[]);
        let (moved_distinct, moved_distinct_order, distinct_target) = rings_dialog::plan_ring_move(
            &distinct, Some(&draft), &distinct_order, 1, -1,
        ).unwrap();
        assert_eq!(distinct_target, 0);
        assert_eq!(moved_distinct.rings[0].schedule.name, distinct.rings[1].schedule.name);
        assert_eq!(moved_distinct.rings[1].schedule.name, distinct.rings[0].schedule.name);
        assert_eq!(moved_distinct_order, vec![
            distinct_tokens[1].clone(), distinct_tokens[0].clone(), cals[0].clone(), cals[1].clone()
        ]);
    }


    #[test]
    fn win32_calendar_tooltip_toolinfo_v2_is_added_and_tracking_becomes_visible() {
        struct DestroyOnDrop(HWND);
        impl Drop for DestroyOnDrop {
            fn drop(&mut self) {
                unsafe {
                    if IsWindow(self.0) != 0 {
                        DestroyWindow(self.0);
                    }
                }
            }
        }

        // TTTOOLINFOW.cbSize must be the V2 size WITHOUT the trailing
        // lpReserved pointer (64 on x64). With the full size_of (72) the real
        // TTM_ADDTOOLW returns 0 and calendar_tooltip_create fails.
        let empty = calendar_tooltip_info(std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(empty.cbSize as usize, TTTOOLINFOW_V2_SIZE);
        assert_eq!(
            TTTOOLINFOW_V2_SIZE + size_of::<*mut c_void>(),
            size_of::<TTTOOLINFOW>(),
            "V2 is the whole struct minus the optional lpReserved pointer"
        );
        #[cfg(target_pointer_width = "64")]
        assert_eq!(TTTOOLINFOW_V2_SIZE, 64, "the live x64 TTM_ADDTOOLW size");

        CALENDAR_TOOLTIP_OLD_PROC.with(|cell| cell.set(0));
        let class = wide("STATIC");
        let title = wide("wclock-tooltip-v2-test");
        let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
        assert!(!hinstance.is_null());
        let main = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                100,
                100,
                300,
                200,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            )
        };
        assert!(
            !main.is_null(),
            "CreateWindowExW(STATIC) failed (GetLastError={})",
            unsafe { GetLastError() }
        );
        let _main_guard = DestroyOnDrop(main);

        // The PRODUCTION create path: it calls TTM_ADDTOOLW with the info this
        // function builds. On the old cbSize it would return Err here.
        let tip = match calendar_tooltip_create(main) {
            Ok(tip) => tip,
            Err(error) => panic!("calendar_tooltip_create failed: {error}"),
        };
        assert!(!tip.is_null());
        assert_eq!(unsafe { IsWindow(tip) }, 1);
        let _tip_guard = DestroyOnDrop(tip);

        // Update the real Unicode text, track the tool at a screen position,
        // then activate it: the native tooltip window must become visible.
        let mut text: Vec<u16> = "Встреча — 14:30, осталось 12 минут ✓".encode_utf16().collect();
        text.push(0);
        let mut info = calendar_tooltip_info(main, text.as_mut_ptr());
        // TTM_UPDATETIPTEXTW has no documented success return (here 0); the
        // visibility below is the real proof that the Unicode text was accepted.
        let _ = unsafe {
            SendMessageW(
                tip,
                TTM_UPDATETIPTEXTW,
                0,
                &mut info as *mut TTTOOLINFOW as LPARAM,
            )
        };
        let packed = ((100u16 as usize) | ((100u16 as usize) << 16)) as LPARAM;
        unsafe { SendMessageW(tip, TTM_TRACKPOSITION, 0, packed) };
        let active = unsafe {
            SendMessageW(
                tip,
                TTM_TRACKACTIVATE,
                1,
                &mut info as *mut TTTOOLINFOW as LPARAM,
            )
        };
        assert_ne!(active, 0, "TTM_TRACKACTIVATE must accept the V2 toolinfo");
        assert_ne!(
            unsafe { IsWindowVisible(tip) },
            0,
            "the tracking Unicode tooltip must become visible"
        );
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        assert_ne!(unsafe { GetWindowRect(tip, &mut rect) }, 0);
        assert!(rect.right > rect.left && rect.bottom > rect.top);

        // Deactivate with the same V2-sized info, then destroy both windows.
        unsafe {
            SendMessageW(
                tip,
                TTM_TRACKACTIVATE,
                0,
                &mut info as *mut TTTOOLINFOW as LPARAM,
            )
        };
        assert_ne!(unsafe { DestroyWindow(tip) }, 0);
        assert_eq!(unsafe { IsWindow(tip) }, 0);
        CALENDAR_TOOLTIP_OLD_PROC.with(|cell| cell.set(0));
        assert_ne!(unsafe { DestroyWindow(main) }, 0);
        assert_eq!(unsafe { IsWindow(main) }, 0);
    }

}


#[cfg(test)]
mod calendar_menu_route_tests {
    use super::*;

    /// The two submenu commands are distinct from the schedules/file dialog
    /// and from every dialog control id. Google must be the explicit login
    /// route; Yandex must only open its own page.
    #[test]
    fn calendar_menu_route_points_google_to_explicit_login_not_a_file() {
        assert_eq!(
            calendar_menu_route(MENU_CALENDAR_CONNECT),
            Some(CalendarMenuRoute::YandexPage)
        );
        assert_eq!(
            calendar_menu_route(MENU_GOOGLE_CONNECT),
            Some(CalendarMenuRoute::GooglePageAndLogin)
        );
        for other in [MENU_SCHEDULES, MENU_WEEK_ARC, MENU_EXIT, 0, 106, 2001, 2024] {
            assert_eq!(calendar_menu_route(other), None, "{other}");
        }
        assert_ne!(MENU_GOOGLE_CONNECT, MENU_SCHEDULES);
        assert_ne!(MENU_GOOGLE_CONNECT, MENU_CALENDAR_CONNECT);
        assert!(MENU_GOOGLE_CONNECT < 2001 && MENU_CALENDAR_CONNECT < 2001);
    }
}
