//! M-WINDOW ring editor dialog: the native Russian Windows dialog for the
//! local schedule list. It lives in the binary crate and reaches the paper
//! window only through super::preview_rings and super::commit_rings.

// START_MODULE_CONTRACT
//   PURPOSE: Edit the local ScheduleList draft in a native Russian Windows dialog with immediate preview, rollback and atomic apply.
//   SCOPE: Modal owner-disabled dialog window, ring list, add/replace JSON files, delete, visibility, order, system color picker, thickness 1..8, single countdown, DPI layout, Apply/Cancel/Esc/close; no persistence, projection or drawing.
//   DEPENDS: M-SCHEDULE
//   LINKS: M-SCHEDULE, M-WINDOW, V-M-SCHEDULE, V-M-WINDOW
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   show - run the modal ring dialog over the supplied draft and wait for Apply, Cancel, Esc or close.
//   Edit - one user-owned draft operation (add, replace, remove, visibility, order, color, thickness, countdown).
//   apply_edit - pure ScheduleList mutation for one operation, returning the new draft and selection.
//   item_text - one listbox row: number, sanitized name, appearance marks and the per-index warning.
//   summary_text - visible/countdown summary line for the current draft.
//   normalize_warnings - align the caller's per-index warnings with the draft length.
//   coverage_warnings - per-index calendar coverage warnings for one local week.
//   warnings_for_monday - coverage_warnings for an explicit Option<Date> week; None gives empty strings.
//   compute_warnings_for_week - per-index warnings for the explicit week and zone, failure-guarded.
//   compute_warnings - the same warnings for super::dialog_monday() (source.now, honours --at).
//   week_refresh_needed, refresh_warnings_if_week_changed - WM_TIMER minute check: recompute warnings after the Monday changes.
//   read_schedule_stream - bounded read (take(MAX+1)) and strict JSON validation of one imported file.
//   read_schedule_file - open a real UTF-16 path and hand it to read_schedule_stream.
//   path_from_wide - UTF-16 file dialog buffer to PathBuf (OsString::from_wide).
//   hex_from_colorref, colorref_from_hex - local #RRGGBB to and from the system COLORREF.
//   dialog_wnd_proc - all window messages; never keeps a Rust borrow across preview/commit or message dispatch.
//   refresh_list, sync_controls, layout_dialog - listbox rows, control state and DPI-scaled placement.
//   pick_schedule_file - native GetOpenFileNameW chooser for the Add/Replace commands.
//   choose_color - native ChooseColorW chooser for the selected ring.
// END_MODULE_MAP

use std::ffi::{c_void, OsString};
use std::fs::File;
use std::io::Read;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};

use w_clock::schedule::{
    Date, LocalOffset, Schedule, ScheduleList, SystemLocalOffset, MAX_SCHEDULE_BYTES,
};

use crate::calendar_sync::appearance::{
    CalendarAppearanceDraft, CalendarStyle, WeekdaysPlacement, MAX_CALENDAR_THICKNESS,
    MAX_RING_GAP, MIN_CALENDAR_THICKNESS, MIN_RING_GAP,
};
use crate::calendar_sync::coordinator::CalendarView;

use windows_sys::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, RECT,
    WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, DrawFrameControl, DrawTextW, FillRect, FrameRect,
    GetMonitorInfoW, GetSysColor, GetSysColorBrush, MonitorFromWindow, SetBkMode, SetTextColor,
    COLOR_BTNFACE, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW,
    COLOR_WINDOWTEXT, DFC_BUTTON, DFCS_BUTTONCHECK, DFCS_CHECKED, DFCS_INACTIVE, DT_END_ELLIPSIS,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, HDC, HFONT, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::{
    ChooseColorW, CommDlgExtendedError, GetOpenFileNameW, CHOOSECOLORW, CC_FULLOPEN, CC_RGBINIT,
    OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_DISABLED, ODS_SELECTED, ODT_LISTBOX, BST_CHECKED,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, IsWindowEnabled, SetFocus, VK_ESCAPE, VK_SPACE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    PeekMessageW, PM_REMOVE,
    GetSystemMetrics, GetWindowLongPtrW, IsDialogMessageW, IsWindow, KillTimer, LoadCursorW,
    MessageBoxW, SetTimer,
    PostQuitMessage, RegisterClassExW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, BM_GETCHECK, BM_SETCHECK,
    BN_CLICKED, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CB_ADDSTRING, CB_GETCURSEL,
    CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST, CBS_HASSTRINGS, CREATESTRUCTW, CS_HREDRAW,
    CS_VREDRAW, GWLP_USERDATA,
    IDC_ARROW, LBN_DBLCLK, LBN_SELCHANGE, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, LB_ADDSTRING,
    LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, LB_SETHORIZONTALEXTENT, MB_ICONERROR, MB_OK,
    MINMAXINFO, MSG, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOW, WM_CLOSE,
    WM_COMMAND, WM_CREATE, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED, WM_GETMINMAXINFO,
    WM_KEYDOWN, WM_NCCREATE, WM_NCDESTROY, WM_QUIT, WM_SETFONT, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_EX_CONTROLPARENT, WS_EX_DLGMODALFRAME, WS_HSCROLL, WS_MAXIMIZEBOX,
    WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_THICKFRAME, WS_VISIBLE, WS_VSCROLL,
    WS_CLIPCHILDREN,
    CallWindowProcW, GWLP_WNDPROC, GetParent, GetScrollPos, LB_GETITEMRECT, LB_ITEMFROMPOINT,
    LB_SETITEMHEIGHT, LBS_HASSTRINGS, LBS_OWNERDRAWFIXED, SB_HORZ, WM_DRAWITEM, WM_LBUTTONDOWN,
    WM_MEASUREITEM, WNDPROC, SW_HIDE, BS_AUTORADIOBUTTON, WS_GROUP,
};

// ---- small layout/style constants -----------------------------------------

const DIALOG_CLASS: &str = "WClockRingsDialog";
const DIALOG_TITLE: &str = "W-Clock — Расписания";
const DIALOG_WIDTH_DIP: i32 = 760;
const DIALOG_HEIGHT_DIP: i32 = 610;
const DIALOG_MIN_WIDTH_DIP: i32 = 600;
const DIALOG_MIN_HEIGHT_DIP: i32 = 520;

/// Per-window one-minute timer that notices the local week boundary while the
/// dialog stays open. The week itself comes from main's dialog_monday().
const TIMER_WEEK_CHECK: usize = 0x51D1;
const TIMER_WEEK_CHECK_MS: u32 = 60_000;

/// Static text styles (winuser.h SS_LEFT is zero, SS_NOPREFIX is 0x80).
const SS_LEFT: u32 = 0x0000;
const SS_NOPREFIX: u32 = 0x0080;
/// SetBkMode(hdc, TRANSPARENT): static labels paint over the dialog face.
const BK_TRANSPARENT: i32 = 1;

const INTRO_TEXT: &str = "Изменения сразу видны на часах. «Применить» сохраняет их, «Отмена» возвращает прежний вид.\nВерхнее видимое расписание — наружное кольцо.";

// Control identifiers: the low word of WM_COMMAND carries them.
const ID_APPLY: usize = 1; // IDOK
const ID_CANCEL: usize = 2; // IDCANCEL
const ID_LIST: usize = 1001;
const ID_ADD: usize = 1002;
const ID_REPLACE: usize = 1003;
const ID_DELETE: usize = 1004;
const ID_TOGGLE: usize = 1005;
const ID_UP: usize = 1006;
const ID_DOWN: usize = 1007;
const ID_COLOR: usize = 1008;
const ID_THICKNESS: usize = 1009;
const ID_COUNTDOWN: usize = 1010;
const ID_GAP_DEC: usize = 1011;
const ID_GAP_INC: usize = 1012;
const ID_DAYS_INSIDE: usize = 1013;
const ID_DAYS_OUTSIDE: usize = 1014;

// ---- pure draft helpers (unit-tested without a window) --------------------

/// One edit of the local draft. The dialog always edits a clone and previews
/// it before the clone becomes the current draft.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
enum Edit {
    Add(Schedule),
    Replace(Schedule),
    Remove,
    ToggleVisible,
    MoveUp,
    MoveDown,
    SetColor(String),
    SetThickness(u8),
    SetCountdown(Option<usize>),
    SetGap(u8),
    SetWeekdays(WeekdaysPlacement),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DraftChange {
    list: ScheduleList,
    selected: Option<usize>,
}

/// Apply one edit to a copy of the draft. None means "nothing to do": no
/// selection, an edge move, or a value rejected by ScheduleList. Add does not
/// need a selection and selects the appended ring.
fn apply_edit(list: &ScheduleList, selected: Option<usize>, edit: &Edit) -> Option<DraftChange> {
    let mut next = list.clone();
    if let Edit::Add(schedule) = edit {
        let added = next.add(schedule.clone()).ok()?;
        return Some(DraftChange {
            list: next,
            selected: Some(added),
        });
    }
    let index = selected?;
    if index >= next.len() {
        return None;
    }
    let new_selected = match edit {
        Edit::Add(_) => unreachable!("Add was handled above"),
        Edit::Replace(schedule) => {
            next.replace(index, schedule.clone()).ok()?;
            Some(index)
        }
        Edit::Remove => {
            if next.remove(index).is_none() {
                return None;
            }
            if next.is_empty() {
                None
            } else {
                Some(index.min(next.len() - 1))
            }
        }
        Edit::ToggleVisible => {
            let visible = next.rings[index].visible;
            if !next.set_visible(index, !visible) {
                return None;
            }
            Some(index)
        }
        Edit::MoveUp => {
            if !next.move_up(index) {
                return None;
            }
            Some(index - 1)
        }
        Edit::MoveDown => {
            if !next.move_down(index) {
                return None;
            }
            Some(index + 1)
        }
        Edit::SetColor(color) => {
            next.set_color(index, color).ok()?;
            Some(index)
        }
        Edit::SetThickness(thickness) => {
            next.set_thickness(index, *thickness).ok()?;
            Some(index)
        }
        Edit::SetCountdown(choice) => {
            next.set_countdown(*choice).ok()?;
            Some(index)
        }
        Edit::SetGap(_) | Edit::SetWeekdays(_) => return None,
    };
    Some(DraftChange {
        list: next,
        selected: new_selected,
    })
}

/// Names and warnings come from user files, so they may contain NUL or line
/// breaks. A listbox string must terminate only at our own terminator and a
/// row must stay one line.
fn sanitize_line(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\0' | '\n' | '\r' | '\t' => clean.push(' '),
            c if (c as u32) < 0x20 || c == '\u{7f}' => clean.push(' '),
            c => clean.push(c),
        }
    }
    clean
}

/// Align the caller's warnings with the current draft: drop extras and pad
/// missing tails with an empty string ("no warning").
fn normalize_warnings(mut warnings: Vec<String>, len: usize) -> Vec<String> {
    warnings.truncate(len);
    warnings.resize(len, String::new());
    warnings
}

/// One listbox row. Index numbers are one-based for the user; all variable
/// text is flattened to one line.
#[allow(dead_code)]
fn item_text(list: &ScheduleList, index: usize, warnings: &[String]) -> String {
    item_text_numbered(list, index, index + 1, warnings)
}

/// The same row with an explicit one-based unified-row number.
fn item_text_numbered(list: &ScheduleList, index: usize, number: usize, warnings: &[String]) -> String {
    let Some(ring) = list.rings.get(index) else {
        return String::new();
    };
    let mut text = format!("{}. {}", number, sanitize_line(&ring.schedule.name));
    let mut marks: Vec<String> = Vec::new();
    if !ring.visible {
        marks.push("скрыто".to_owned());
    }
    if list.countdown == Some(index) {
        marks.push("отсчёт".to_owned());
    }
    marks.push(format!("толщина {}", ring.thickness));
    marks.push(ring.color.clone());
    text.push_str("  —  ");
    text.push_str(&marks.join(" · "));
    if let Some(warning) = warnings.get(index) {
        if !warning.is_empty() {
            text.push_str("  ⚠ ");
            text.push_str(&sanitize_line(warning));
        }
    }
    text
}

fn summary_text(list: &ScheduleList) -> String {
    if list.is_empty() {
        return "Расписаний нет. Добавьте JSON-файл расписания — часы вернутся к исходному виду."
            .to_owned();
    }
    let visible = list.visible_rings().count();
    let countdown = match list.countdown_ring() {
        Some(ring) => format!("«{}»", sanitize_line(&ring.schedule.name)),
        None => "нет".to_owned(),
    };
    format!(
        "Расписаний: {} · видимых: {} · отсчёт: {}",
        list.len(),
        visible,
        countdown
    )
}

/// The thickness combobox has exactly the sixteen indexes 0..15 for 1..=16.
fn thickness_from_combo_index(index: usize) -> Option<u8> {
    if index < 16 {
        Some(index as u8 + 1)
    } else {
        None
    }
}

/// #RRGGBB -> COLORREF (0x00BBGGRR). The dialog and tests only see validated
/// list colors, so an invalid shape simply maps to the black fallback.
fn colorref_from_hex(hex: &str) -> Option<COLORREF> {
    if hex.len() != 7 || !hex.starts_with('#') {
        return None;
    }
    let red = u8::from_str_radix(&hex[1..3], 16).ok()?;
    let green = u8::from_str_radix(&hex[3..5], 16).ok()?;
    let blue = u8::from_str_radix(&hex[5..7], 16).ok()?;
    Some(u32::from(red) | (u32::from(green) << 8) | (u32::from(blue) << 16))
}

fn hex_from_colorref(color: COLORREF) -> String {
    format!(
        "#{:02x}{:02x}{:02x}",
        color & 0xff,
        (color >> 8) & 0xff,
        (color >> 16) & 0xff
    )
}

// ---- combined local + calendar rows ---------------------------------------

/// One selected listbox row: the local schedules come first, then the calendar
/// rows of the appearance draft (Yandex, then Google).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RingSelection {
    Local(usize),
    Yandex(usize),
    Google(usize),
}

fn calendar_row_count(calendar: Option<&CalendarAppearanceDraft>) -> usize {
    calendar
        .map(|calendar| calendar.collections.len() + calendar.google_collections.len())
        .unwrap_or(0)
}

/// One entry of the unified order: a stable token plus the draft row it
/// currently identifies. Default order is locals, then Yandex, then Google.
fn ring_order_entries(
    list: &ScheduleList,
    calendar: Option<&CalendarAppearanceDraft>,
) -> Vec<(String, RingSelection)> {
    let mut entries: Vec<(String, RingSelection)> = super::local_ring_order_tokens(list)
        .into_iter()
        .enumerate()
        .map(|(index, token)| (token, RingSelection::Local(index)))
        .collect();
    if let Some(calendar) = calendar {
        let tokens = super::calendar_draft_order_tokens(calendar);
        let mut next = 0usize;
        for index in 0..calendar.collections.len() {
            entries.push((
                tokens.get(next).cloned().unwrap_or_default(),
                RingSelection::Yandex(index),
            ));
            next += 1;
        }
        for index in 0..calendar.google_collections.len() {
            entries.push((
                tokens.get(next).cloned().unwrap_or_default(),
                RingSelection::Google(index),
            ));
            next += 1;
        }
    }
    entries
}

/// Permutation of the default entries according to the requested order. Stale
/// or missing tokens are ignored; new tokens are appended in default order.
fn ring_order_permutation(
    entries: &[(String, RingSelection)],
    requested: &[String],
) -> Vec<usize> {
    let mut used = vec![false; entries.len()];
    let mut permutation = Vec::with_capacity(entries.len());
    for wanted in requested {
        if let Some(index) = (0..entries.len()).find(|&i| !used[i] && entries[i].0 == *wanted) {
            used[index] = true;
            permutation.push(index);
        }
    }
    for (index, was_used) in used.iter().enumerate() {
        if !was_used {
            permutation.push(index);
        }
    }
    permutation
}

/// The complete normalized unified order for these drafts.
pub(crate) fn normalize_ring_order(
    list: &ScheduleList,
    calendar: Option<&CalendarAppearanceDraft>,
    requested: &[String],
) -> Vec<String> {
    let entries = ring_order_entries(list, calendar);
    ring_order_permutation(&entries, requested)
        .into_iter()
        .map(|index| entries[index].0.clone())
        .collect()
}

/// Listbox rows in the working unified order (locals and calendars interleaved).
pub(crate) fn ordered_rows(
    list: &ScheduleList,
    calendar: Option<&CalendarAppearanceDraft>,
    order: &[String],
) -> Vec<RingSelection> {
    let entries = ring_order_entries(list, calendar);
    ring_order_permutation(&entries, order)
        .into_iter()
        .map(|index| entries[index].1)
        .collect()
}

/// Reorder the local ScheduleList so its relative local order matches the
/// given unified rows, keeping the countdown on the same schedule.
pub(crate) fn reorder_local_list_for_rows(list: &ScheduleList, rows: &[RingSelection]) -> ScheduleList {
    let mut rings = Vec::with_capacity(list.rings.len());
    let mut countdown = None;
    for selection in rows {
        if let RingSelection::Local(index) = *selection {
            if let Some(ring) = list.rings.get(index) {
                let new_index = rings.len();
                if list.countdown == Some(index) {
                    countdown = Some(new_index);
                }
                rings.push(ring.clone());
            }
        }
    }
    ScheduleList { rings, countdown }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct LocalControlsEnabled {
    add: bool,
    replace: bool,
    delete: bool,
    toggle: bool,
    up: bool,
    down: bool,
}

/// Local schedule commands are applicable only to a selected local row. A
/// calendar row has no add/replace/delete/visibility/order/countdown operation.
fn local_controls_enabled(
    selection: Option<RingSelection>,
    local_len: usize,
) -> LocalControlsEnabled {
    match selection {
        Some(RingSelection::Local(index)) if index < local_len => LocalControlsEnabled {
            add: true,
            replace: true,
            delete: true,
            toggle: true,
            up: index > 0,
            down: index + 1 < local_len,
        },
        // With nothing selected Add is the old always-available command; a
        // selected calendar row leaves only its colour and thickness.
        None => LocalControlsEnabled {
            add: true,
            ..LocalControlsEnabled::default()
        },
        Some(_) => LocalControlsEnabled::default(),
    }
}

fn rgb_from_hex(hex: &str) -> Option<[u8; 3]> {
    if hex.len() != 7 || !hex.starts_with('#') {
        return None;
    }
    Some([
        u8::from_str_radix(&hex[1..3], 16).ok()?,
        u8::from_str_radix(&hex[3..5], 16).ok()?,
        u8::from_str_radix(&hex[5..7], 16).ok()?,
    ])
}

fn colorref_from_rgb(rgb: [u8; 3]) -> COLORREF {
    u32::from(rgb[0]) | (u32::from(rgb[1]) << 8) | (u32::from(rgb[2]) << 16)
}

fn rgb_from_colorref(color: COLORREF) -> [u8; 3] {
    [color as u8, (color >> 8) as u8, (color >> 16) as u8]
}

/// Apply one colour/thickness edit to the selected calendar draft row. Local
/// schedules are never touched; every other edit is inapplicable to a calendar.
/// Thickness is validated 1..=16, never clamped.
fn apply_calendar_edit(
    calendar: &CalendarAppearanceDraft,
    selection: RingSelection,
    edit: &Edit,
) -> Option<CalendarAppearanceDraft> {
    let mut next = calendar.clone();
    match edit {
        Edit::SetGap(gap) => {
            if !(MIN_RING_GAP..=MAX_RING_GAP).contains(gap) {
                return None;
            }
            next.appearance.gap = *gap;
            return Some(next);
        }
        Edit::SetWeekdays(placement) => {
            next.appearance.weekdays = *placement;
            return Some(next);
        }
        _ => {}
    }
    let apply = |visible: &mut bool, style: &mut CalendarStyle| -> Option<()> {
        match edit {
            Edit::SetColor(hex) => style.color = rgb_from_hex(hex)?,
            Edit::SetThickness(thickness) => {
                if !(MIN_CALENDAR_THICKNESS..=MAX_CALENDAR_THICKNESS).contains(thickness) {
                    return None;
                }
                style.thickness = *thickness;
            }
            // The checkbox / old toggle button changes ONLY the draft's
            // visibility; subscription is a separate calendar state.
            Edit::ToggleVisible => *visible = !*visible,
            _ => return None,
        }
        Some(())
    };
    match selection {
        RingSelection::Local(_) => return None,
        RingSelection::Yandex(index) => {
            let row = next.collections.get_mut(index)?;
            apply(&mut row.visible, &mut row.style)?;
        }
        RingSelection::Google(index) => {
            let row = next.google_collections.get_mut(index)?;
            apply(&mut row.visible, &mut row.style)?;
        }
    }
    Some(next)
}

/// One safe display label of a calendar row, in the same order as
/// `CalendarAppearanceDraft::from_view(view)`: Yandex collections first, then
/// Google calendars. The owner is the login / numbered account, never an
/// internal key, href, sub or calendar id.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CalendarRowLabel {
    provider: &'static str,
    name: String,
    owner: String,
}

fn calendar_row_labels(view: &CalendarView) -> Vec<CalendarRowLabel> {
    let mut rows = Vec::new();
    for profile in &view.profiles {
        let owner = sanitize_line(profile.login());
        for collection in &profile.collections {
            rows.push(CalendarRowLabel {
                provider: "Яндекс",
                name: sanitize_line(&crate::calendar_dialog::clean_collection_name(
                    collection.display_name.as_deref(),
                )),
                owner: owner.clone(),
            });
        }
    }
    for (index, account) in view.google_accounts.iter().enumerate() {
        let owner = sanitize_line(&crate::calendar_dialog::google_account_numbered_label(
            index, account,
        ));
        for calendar in &account.calendars {
            rows.push(CalendarRowLabel {
                provider: "Google",
                name: sanitize_line(&crate::calendar_dialog::clean_collection_name(
                    calendar.display_name.as_deref(),
                )),
                owner: owner.clone(),
            });
        }
    }
    rows
}

fn calendar_item_text(
    number: usize,
    label: &CalendarRowLabel,
    visible: bool,
    style: CalendarStyle,
) -> String {
    let mut marks: Vec<String> = Vec::new();
    if !visible {
        marks.push("скрыт".to_owned());
    }
    marks.push(format!("толщина {}", style.thickness));
    marks.push(format!(
        "#{:02x}{:02x}{:02x}",
        style.color[0], style.color[1], style.color[2]
    ));
    format!(
        "{number}. {} · {} — {}  —  {}",
        label.provider,
        label.name,
        label.owner,
        marks.join(" · ")
    )
}

fn selected_thickness(
    selection: Option<RingSelection>,
    list: &ScheduleList,
    calendar: Option<&CalendarAppearanceDraft>,
) -> Option<u8> {
    match selection? {
        RingSelection::Local(index) => list.rings.get(index).map(|ring| ring.thickness),
        RingSelection::Yandex(index) => calendar?
            .collections
            .get(index)
            .map(|row| row.style.thickness),
        RingSelection::Google(index) => calendar?
            .google_collections
            .get(index)
            .map(|row| row.style.thickness),
    }
}

/// Per-index calendar coverage warnings for the supplied local week and zone.
fn coverage_warnings<Z: LocalOffset>(
    list: &ScheduleList,
    monday: Date,
    zone: &Z,
) -> Vec<String> {
    list.week_projections(monday, zone)
        .into_iter()
        .map(|projection| projection.warning_message().unwrap_or_default())
        .collect()
}

/// Per-index warnings for the explicitly supplied local week. None means the
/// dialog week is unavailable, so every index gets the empty "unknown" value.
fn warnings_for_monday<Z: LocalOffset>(
    list: &ScheduleList,
    monday: Option<Date>,
    zone: &Z,
) -> Vec<String> {
    let Some(monday) = monday else {
        return vec![String::new(); list.len()];
    };
    coverage_warnings(list, monday, zone)
}

/// Recompute warnings for the dialog's week supplied by main's clock source.
/// dialog_monday() honours --at and the current local time, unlike a private
/// SystemTime::now() that would make the 2030 warning vanish after an edit.
/// A failed Windows time-zone lookup would make the fallback offset's
/// coverage a guess, so in that case every warning becomes the empty
/// "unknown" value instead of a false claim.
fn compute_warnings_for_week(list: &ScheduleList, monday: Option<Date>) -> Vec<String> {
    let zone = SystemLocalOffset::current();
    let warnings = warnings_for_monday(list, monday, &zone);
    if zone.take_failure() {
        return vec![String::new(); list.len()];
    }
    warnings
}

fn compute_warnings(list: &ScheduleList) -> Vec<String> {
    compute_warnings_for_week(list, super::dialog_monday())
}

// ---- file import ------------------------------------------------------------

/// UTF-16 file-dialog buffer to a real OS path.
fn path_from_wide(units: &[u16]) -> PathBuf {
    PathBuf::from(OsString::from_wide(units))
}

/// Read at most MAX+1 bytes: reaching MAX+1 proves the file is over the
/// 1 MiB contract limit without loading an arbitrarily large file. JSON
/// structure, dates and semantics are then checked by Schedule::from_json.
fn read_schedule_stream<R: Read>(reader: R) -> Result<Schedule, String> {
    let mut bytes = Vec::new();
    let mut limited = reader.take((MAX_SCHEDULE_BYTES as u64) + 1);
    limited
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Не удалось прочитать файл: {error}"))?;
    if bytes.len() > MAX_SCHEDULE_BYTES {
        return Err(
            "Файл больше 1 МиБ: расписание W-Clock v1 ограничено 1 МиБ.".to_owned(),
        );
    }
    Schedule::from_json(&bytes)
        .map_err(|error| format!("Файл не является корректным расписанием W-Clock v1: {error}"))
}

fn read_schedule_file(path: &Path) -> Result<Schedule, String> {
    let file = File::open(path)
        .map_err(|error| format!("Не удалось открыть файл «{}»: {error}", path.display()))?;
    read_schedule_stream(file)
        .map_err(|error| format!("Файл «{}»: {error}", path.display()))
}

// ---- dialog state and Win32 plumbing ---------------------------------------

#[derive(Clone, Copy)]
struct Controls {
    list: HWND,
    intro: HWND,
    summary: HWND,
    add: HWND,
    replace: HWND,
    delete: HWND,
    toggle: HWND,
    up: HWND,
    down: HWND,
    color: HWND,
    thickness_label: HWND,
    thickness: HWND,
    countdown: HWND,
    gap_label: HWND,
    gap_minus: HWND,
    gap_value: HWND,
    gap_plus: HWND,
    days_label: HWND,
    days_inside: HWND,
    days_outside: HWND,
    apply: HWND,
    cancel: HWND,
}

impl Controls {
    fn empty() -> Self {
        Self {
            list: null_mut(),
            intro: null_mut(),
            summary: null_mut(),
            add: null_mut(),
            replace: null_mut(),
            delete: null_mut(),
            toggle: null_mut(),
            up: null_mut(),
            down: null_mut(),
            color: null_mut(),
            thickness_label: null_mut(),
            thickness: null_mut(),
            countdown: null_mut(),
            gap_label: null_mut(),
            gap_minus: null_mut(),
            gap_value: null_mut(),
            gap_plus: null_mut(),
            days_label: null_mut(),
            days_inside: null_mut(),
            days_outside: null_mut(),
            apply: null_mut(),
            cancel: null_mut(),
        }
    }

    fn all(&self) -> [HWND; 22] {
        [
            self.list,
            self.intro,
            self.summary,
            self.add,
            self.replace,
            self.delete,
            self.toggle,
            self.up,
            self.down,
            self.color,
            self.thickness_label,
            self.thickness,
            self.countdown,
            self.gap_label,
            self.gap_minus,
            self.gap_value,
            self.gap_plus,
            self.days_label,
            self.days_inside,
            self.days_outside,
            self.apply,
            self.cancel,
        ]
    }
}

/// The one heap-owned dialog state. The HWND keeps only its raw pointer in
/// GWLP_USERDATA. The show loop owns the Box until the window is destroyed.
struct Dialog {
    hwnd: HWND,
    owner: HWND,
    hinstance: HINSTANCE,
    controls: Controls,
    draft: ScheduleList,
    warnings: Vec<String>,
    /// The local week the current warnings were computed for.
    week_monday: Option<Date>,
    /// Calendar appearance draft edited by this dialog. None without a
    /// calendar view: the window then behaves exactly as before.
    calendar: Option<CalendarAppearanceDraft>,
    /// Safe labels of the calendar draft rows (Yandex first, then Google).
    calendar_labels: Vec<CalendarRowLabel>,
    /// Unified local+calendar ring order (stable tokens). Every listbox row is
    /// resolved through this order, not through a fixed local-then-calendar
    /// index. Normalized to exactly the current entrants.
    order: Vec<String>,
    selected: Option<usize>,
    dpi: u32,
    font: HFONT,
    list_proc: isize,
    custom_colors: [COLORREF; 16],
    busy: bool,
    done: bool,
    creation_error: Option<String>,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Logical dialog pixels to physical pixels at the current window DPI.
fn scale_dip(dip: i32, dpi: u32) -> i32 {
    let dpi = i64::from(dpi.max(1));
    ((i64::from(dip) * dpi + 48) / 96) as i32
}

fn dialog_ptr(hwnd: HWND) -> *mut Dialog {
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Dialog }
}

fn make_font(dpi: u32) -> HFONT {
    let face = wide("Segoe UI");
    // 10 pt: height is negative for a character-height request.
    let height = -(((dpi as i32) * 10 + 36) / 72);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            400, // FW_NORMAL
            0,
            0,
            0,
            1, // DEFAULT_CHARSET
            0,
            0,
            5, // CLEARTYPE_QUALITY
            0,
            face.as_ptr(),
        )
    }
}

/// Create the ten clickable controls, two labels, the summary and the listbox.
/// Raw pointer field access is deliberate: CreateWindowExW sends parent
/// notifications, so no &mut Dialog may be alive while a child is created.
unsafe fn create_children(d: *mut Dialog) -> Result<(), String> {
    let parent = (*d).hwnd;
    let hinstance = (*d).hinstance;
    let font = (*d).font;
    let make = |class: &str, text: &str, style: u32, id: usize| -> Result<HWND, String> {
        let class_w = wide(class);
        let text_w = wide(text);
        let child = CreateWindowExW(
            0,
            class_w.as_ptr(),
            text_w.as_ptr(),
            style | WS_CHILD | WS_VISIBLE,
            0,
            0,
            10,
            10,
            parent,
            id as *mut c_void,
            hinstance,
            null(),
        );
        if child.is_null() {
            return Err(format!(
                "Не удалось создать элемент управления «{class}» (GetLastError={}).",
                GetLastError()
            ));
        }
        SendMessageW(child, WM_SETFONT, font as WPARAM, 1);
        Ok(child)
    };

    let list_style = WS_TABSTOP
        | WS_VSCROLL
        | WS_HSCROLL
        | WS_BORDER
        | (LBS_NOTIFY as u32)
        | (LBS_NOINTEGRALHEIGHT as u32)
        | (LBS_OWNERDRAWFIXED as u32)
        | (LBS_HASSTRINGS as u32);
    let button_style = WS_TABSTOP | (BS_PUSHBUTTON as u32);
    let label_style = SS_LEFT | SS_NOPREFIX;

    (*d).controls.list = make("LISTBOX", "", list_style, ID_LIST)?;
    let list_hwnd = (*d).controls.list;
    SendMessageW(list_hwnd, LB_SETITEMHEIGHT, 0, ring_row_height((*d).dpi) as LPARAM);
    (*d).list_proc = GetWindowLongPtrW(list_hwnd, GWLP_WNDPROC);
    if (*d).list_proc != 0 && (*d).list_proc != -1 {
        SetWindowLongPtrW(
            list_hwnd,
            GWLP_WNDPROC,
            ring_list_subclass_proc as *const () as usize as isize,
        );
    }
    (*d).controls.intro = make("STATIC", INTRO_TEXT, label_style, 0)?;
    (*d).controls.summary = make("STATIC", "", label_style, 0)?;
    (*d).controls.add = make("BUTTON", "Добавить JSON…", button_style, ID_ADD)?;
    (*d).controls.replace = make("BUTTON", "Заменить файл…", button_style, ID_REPLACE)?;
    (*d).controls.delete = make("BUTTON", "Удалить", button_style, ID_DELETE)?;
    (*d).controls.toggle = make("BUTTON", "Скрыть", button_style, ID_TOGGLE)?;
    (*d).controls.up = make("BUTTON", "Выше", button_style, ID_UP)?;
    (*d).controls.down = make("BUTTON", "Ниже", button_style, ID_DOWN)?;
    (*d).controls.color = make("BUTTON", "Цвет…", button_style, ID_COLOR)?;
    (*d).controls.thickness_label = make("STATIC", "Толщина:", label_style, 0)?;

    let combo_style = WS_TABSTOP
        | WS_VSCROLL
        | (CBS_DROPDOWNLIST as u32)
        | (CBS_HASSTRINGS as u32);
    let combo = make("COMBOBOX", "", combo_style, ID_THICKNESS)?;
    for thickness in 1..=16u8 {
        let text = thickness.to_string();
        let text_w = wide(&text);
        SendMessageW(combo, CB_ADDSTRING, 0, text_w.as_ptr() as LPARAM);
    }
    (*d).controls.thickness = combo;

    let check_style = WS_TABSTOP | (BS_AUTOCHECKBOX as u32);
    (*d).controls.countdown = make("BUTTON", "Отсчёт по выбранному", check_style, ID_COUNTDOWN)?;
    // T-005: shared gap 0..=8 and weekdays placement now live here, in the ONE
    // ring-appearance window, not in «Календари».
    let step_style = WS_TABSTOP | (BS_PUSHBUTTON as u32);
    let radio_style = WS_TABSTOP | (BS_AUTORADIOBUTTON as u32);
    (*d).controls.gap_label = make("STATIC", "Зазор 0–8:", label_style, 0)?;
    (*d).controls.gap_minus = make("BUTTON", "−", step_style, ID_GAP_DEC)?;
    (*d).controls.gap_value = make("STATIC", "2", label_style, 0)?;
    (*d).controls.gap_plus = make("BUTTON", "+", step_style, ID_GAP_INC)?;
    (*d).controls.days_label = make("STATIC", "Дни недели:", label_style, 0)?;
    (*d).controls.days_inside = make("BUTTON", "Внутри", radio_style | WS_GROUP, ID_DAYS_INSIDE)?;
    (*d).controls.days_outside = make("BUTTON", "Снаружи", radio_style, ID_DAYS_OUTSIDE)?;
    let default_style = WS_TABSTOP | (BS_DEFPUSHBUTTON as u32);
    (*d).controls.apply = make("BUTTON", "Применить", default_style, ID_APPLY)?;
    let cancel_style = WS_TABSTOP | (BS_PUSHBUTTON as u32);
    (*d).controls.cancel = make("BUTTON", "Отмена", cancel_style, ID_CANCEL)?;
    Ok(())
}

unsafe fn initialize_dialog(d: *mut Dialog) -> Result<(), String> {
    let hwnd = (*d).hwnd;
    let actual_dpi = GetDpiForWindow(hwnd);
    if actual_dpi != 0 {
        (*d).dpi = actual_dpi;
    }
    let font = make_font((*d).dpi);
    if font.is_null() {
        return Err(format!(
            "Не удалось создать системный шрифт (GetLastError={}).",
            GetLastError()
        ));
    }
    (*d).font = font;
    create_children(d)?;
    refresh_list(hwnd);
    layout_dialog(hwnd);
    Ok(())
}

/// Fill the listbox from the draft and refresh every dependent control.
/// The row text is flattened before LB_ADDSTRING, so embedded NUL in a name
/// can never truncate another row.
unsafe fn refresh_list(hwnd: HWND) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    let list_hwnd = (*d).controls.list;
    if list_hwnd.is_null() {
        return;
    }
    let draft = (*d).draft.clone();
    let calendar = (*d).calendar.clone();
    let order = (*d).order.clone();
    let labels = (*d).calendar_labels.clone();
    let warnings = (*d).warnings.clone();
    let rows = ordered_rows(&draft, calendar.as_ref(), &order);
    let count = rows.len();
    let labels_ok = calendar
        .as_ref()
        .is_some_and(|calendar| labels.len() == calendar.collections.len() + calendar.google_collections.len());
    let mut texts = Vec::with_capacity(count);
    let mut widest = 0usize;
    for (row_index, selection) in rows.iter().enumerate() {
        let text = match *selection {
            RingSelection::Local(index) => {
                item_text_numbered(&draft, index, row_index + 1, &warnings)
            }
            RingSelection::Yandex(index) => match (calendar.as_ref(), labels_ok) {
                (Some(calendar), true) if index < calendar.collections.len() => {
                    let row = &calendar.collections[index];
                    calendar_item_text(row_index + 1, &labels[index], row.visible, row.style)
                }
                _ => String::new(),
            },
            RingSelection::Google(index) => match (calendar.as_ref(), labels_ok) {
                (Some(calendar), true) if index < calendar.google_collections.len() => {
                    let row = &calendar.google_collections[index];
                    let label_index = calendar.collections.len() + index;
                    calendar_item_text(row_index + 1, &labels[label_index], row.visible, row.style)
                }
                _ => String::new(),
            },
        };
        widest = widest.max(text.chars().count());
        texts.push(text);
    }
    SendMessageW(list_hwnd, LB_RESETCONTENT, 0, 0);
    for text in &texts {
        let text_w = wide(text);
        SendMessageW(list_hwnd, LB_ADDSTRING, 0, text_w.as_ptr() as LPARAM);
    }
    let selected = (*d).selected.filter(|index| *index < count);
    (*d).selected = selected;
    let cursor = selected.unwrap_or(usize::MAX);
    SendMessageW(list_hwnd, LB_SETCURSEL, cursor, 0);
    // Rough horizontal extent: enough to scroll long names; the listbox still clips.
    let extent = ((widest as i64) * 8 * i64::from((*d).dpi) / 96).min(i32::MAX as i64) as usize;
    SendMessageW(list_hwnd, LB_SETHORIZONTALEXTENT, extent.max(1), 0);
    sync_controls(hwnd);
}

/// Enabled states, toggle label, thickness and countdown values, summary.
/// Only the current draft and supplied warnings are read; no preview call is
/// made here (selection changes are not draft edits).
unsafe fn sync_controls(hwnd: HWND) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    let c = (*d).controls;
    if c.list.is_null() {
        return;
    }
    let local_len = (*d).draft.len();
    let rows = ordered_rows(&(*d).draft, (*d).calendar.as_ref(), &(*d).order);
    let count = rows.len();
    let selected = (*d).selected.filter(|index| *index < count);
    (*d).selected = selected;
    let selection = selected.and_then(|index| rows.get(index).copied());
    let local = match selection {
        Some(RingSelection::Local(index)) => Some(index),
        _ => None,
    };
    let visible = match selection {
        Some(RingSelection::Local(index)) => (&(*d).draft.rings).get(index).map(|ring| ring.visible),
        Some(RingSelection::Yandex(index)) => (*d)
            .calendar
            .as_ref()
            .and_then(|calendar| calendar.collections.get(index))
            .map(|row| row.visible),
        Some(RingSelection::Google(index)) => (*d)
            .calendar
            .as_ref()
            .and_then(|calendar| calendar.google_collections.get(index))
            .map(|row| row.visible),
        None => None,
    }
    .unwrap_or(false);
    let enabled = |value: bool| -> i32 {
        if value {
            1
        } else {
            0
        }
    };
    let local_controls = local_controls_enabled(selection, local_len);

    EnableWindow(c.add, enabled(local_controls.add));
    EnableWindow(c.apply, 1);
    EnableWindow(c.cancel, 1);
    EnableWindow(c.replace, enabled(local_controls.replace));
    EnableWindow(c.delete, enabled(local_controls.delete));
    // Toggle works for local AND calendar rows (it is the old button next to
    // the owner-drawn checkbox); order works for any selected ring.
    EnableWindow(c.toggle, enabled(selection.is_some()));
    EnableWindow(c.up, enabled(selected.is_some_and(|index| index > 0)));
    EnableWindow(c.down, enabled(selected.is_some_and(|index| index + 1 < count)));
    EnableWindow(c.color, enabled(selected.is_some()));
    EnableWindow(c.thickness, enabled(selected.is_some()));
    EnableWindow(c.countdown, enabled(local.is_some() && visible));

    let toggle_text = if selection.is_some() && visible {
        "Скрыть"
    } else {
        "Показать"
    };
    let toggle_w = wide(toggle_text);
    SetWindowTextW(c.toggle, toggle_w.as_ptr());

    let index = selected_thickness(selection, &(*d).draft, (*d).calendar.as_ref())
        .map(|thickness| thickness as usize - 1)
        .unwrap_or(usize::MAX);
    SendMessageW(c.thickness, CB_SETCURSEL, index, 0);

    let checked = local
        .map(|index| (*d).draft.countdown == Some(index))
        .unwrap_or(false);
    SendMessageW(
        c.countdown,
        BM_SETCHECK,
        if checked {
            BST_CHECKED as WPARAM
        } else {
            0
        },
        0,
    );

    let summary = summary_text(&(*d).draft);
    let summary_w = wide(&summary);
    SetWindowTextW(c.summary, summary_w.as_ptr());

    // Shared ring options: shown only when a calendar draft exists.
    let has_calendar = (*d).calendar.is_some();
    for control in [
        c.gap_label,
        c.gap_minus,
        c.gap_value,
        c.gap_plus,
        c.days_label,
        c.days_inside,
        c.days_outside,
    ] {
        ShowWindow(control, if has_calendar { SW_SHOW } else { SW_HIDE });
    }
    let (gap, days_inside) = (*d)
        .calendar
        .as_ref()
        .map(|calendar| {
            (
                calendar.appearance.gap,
                calendar.appearance.weekdays == WeekdaysPlacement::Inside,
            )
        })
        .unwrap_or((2, true));
    let gap_w = wide(&gap.to_string());
    SetWindowTextW(c.gap_value, gap_w.as_ptr());
    SendMessageW(
        c.days_inside,
        BM_SETCHECK,
        if days_inside { BST_CHECKED as WPARAM } else { 0 },
        0,
    );
    SendMessageW(
        c.days_outside,
        BM_SETCHECK,
        if !days_inside { BST_CHECKED as WPARAM } else { 0 },
        0,
    );
    EnableWindow(c.gap_minus, enabled(has_calendar && gap > MIN_RING_GAP));
    EnableWindow(c.gap_plus, enabled(has_calendar && gap < MAX_RING_GAP));
    EnableWindow(c.days_inside, enabled(has_calendar));
    EnableWindow(c.days_outside, enabled(has_calendar));
}

/// DPI-scaled placement. The listbox takes the free middle and the button
/// rows are bottom-anchored, so a taller window only grows the list.
unsafe fn layout_dialog(hwnd: HWND) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    let c = (*d).controls;
    if c.list.is_null() || c.apply.is_null() {
        return;
    }
    let mut client: RECT = zeroed();
    if GetClientRect(hwnd, &mut client) == 0 {
        return;
    }
    let width = client.right - client.left;
    let height = client.bottom - client.top;
    if width <= 0 || height <= 0 {
        return;
    }
    let dpi = (*d).dpi;
    let margin = scale_dip(12, dpi);
    let gap = scale_dip(6, dpi);
    let button_height = scale_dip(28, dpi);
    let bottom_y = height - margin - button_height;
    let row_c_y = bottom_y - gap - button_height;
    let row_b_y = row_c_y - gap - button_height;
    let row_a_y = row_b_y - gap - button_height;
    let opts_y = row_a_y - gap - button_height;
    let summary_height = scale_dip(20, dpi);
    let summary_y = opts_y - gap - summary_height;
    let list_top = scale_dip(46, dpi);
    let list_height = (summary_y - gap - list_top).max(scale_dip(80, dpi));
    let content_width = width - 2 * margin;

    let place = |control: HWND, x: i32, y: i32, cx: i32, cy: i32| {
        if !control.is_null() {
            unsafe {
                SetWindowPos(
                    control,
                    null_mut(),
                    x,
                    y,
                    cx.max(1),
                    cy.max(1),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    };

    place(c.intro, margin, scale_dip(6, dpi), content_width, scale_dip(34, dpi));
    place(c.list, margin, list_top, content_width, list_height);
    place(c.summary, margin, summary_y, content_width, summary_height);

    let add_width = scale_dip(150, dpi);
    let replace_width = scale_dip(160, dpi);
    let delete_width = scale_dip(110, dpi);
    let mut x = margin;
    place(c.add, x, row_a_y, add_width, button_height);
    x += add_width + gap;
    place(c.replace, x, row_a_y, replace_width, button_height);
    x += replace_width + gap;
    place(c.delete, x, row_a_y, delete_width, button_height);

    let toggle_width = scale_dip(120, dpi);
    let up_width = scale_dip(90, dpi);
    let down_width = scale_dip(90, dpi);
    let color_width = scale_dip(110, dpi);
    x = margin;
    place(c.toggle, x, row_b_y, toggle_width, button_height);
    x += toggle_width + gap;
    place(c.up, x, row_b_y, up_width, button_height);
    x += up_width + gap;
    place(c.down, x, row_b_y, down_width, button_height);
    x += down_width + gap;
    place(c.color, x, row_b_y, color_width, button_height);

    let label_width = scale_dip(78, dpi);
    let combo_width = scale_dip(64, dpi);
    x = margin;
    place(c.thickness_label, x, row_c_y, label_width, button_height);
    x += label_width + scale_dip(2, dpi);
    // A combobox height includes its drop-down list; only the top is shown closed.
    place(c.thickness, x, row_c_y, combo_width, scale_dip(220, dpi));
    x += combo_width + scale_dip(10, dpi);
    let remaining = (width - margin - x).max(scale_dip(80, dpi));
    place(
        c.countdown,
        x,
        row_c_y,
        scale_dip(260, dpi).min(remaining),
        button_height,
    );

    // T-005 shared ring options in the same window: gap 0..=8 and weekdays.
    let mut how_x = margin;
    let small_label_h = scale_dip(20, dpi);
    let gap_label_w = scale_dip(84, dpi);
    place(c.gap_label, how_x, opts_y + scale_dip(4, dpi), gap_label_w, small_label_h);
    how_x += gap_label_w;
    let step_w = scale_dip(26, dpi);
    place(c.gap_minus, how_x, opts_y, step_w, button_height);
    how_x += step_w;
    place(c.gap_value, how_x, opts_y + scale_dip(4, dpi), scale_dip(24, dpi), small_label_h);
    how_x += scale_dip(24, dpi);
    place(c.gap_plus, how_x, opts_y, step_w, button_height);
    how_x += step_w + gap;
    let days_label_w = scale_dip(86, dpi);
    place(c.days_label, how_x, opts_y + scale_dip(4, dpi), days_label_w, small_label_h);
    how_x += days_label_w;
    let radio_w = scale_dip(84, dpi);
    place(c.days_inside, how_x, opts_y, radio_w, button_height);
    how_x += radio_w;
    place(c.days_outside, how_x, opts_y, radio_w, button_height);

    let apply_width = scale_dip(110, dpi);
    let cancel_width = scale_dip(100, dpi);
    let cancel_x = width - margin - cancel_width;
    let apply_x = cancel_x - gap - apply_width;
    place(c.apply, apply_x, bottom_y, apply_width, button_height);
    place(c.cancel, cancel_x, bottom_y, cancel_width, button_height);
}

/// Centre the dialog on the owner's monitor work area while keeping it fully
/// visible; a missing monitor falls back to the primary screen rectangle.
unsafe fn placement(owner: HWND, width: i32, height: i32) -> (i32, i32) {
    if !owner.is_null() {
        let monitor = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        if !monitor.is_null() && GetMonitorInfoW(monitor, &mut info) != 0 {
            let work = info.rcWork;
            let x = work.left + ((work.right - work.left - width).max(0) / 2);
            let y = work.top + ((work.bottom - work.top - height).max(0) / 2);
            return (x, y);
        }
    }
    let screen_width = GetSystemMetrics(SM_CXSCREEN);
    let screen_height = GetSystemMetrics(SM_CYSCREEN);
    (
        (screen_width - width).max(0) / 2,
        (screen_height - height).max(0) / 2,
    )
}

// ---- commands, error reporting and modal window procedure -------------------

fn show_error(hwnd: HWND, text: &str) {
    let title = wide(DIALOG_TITLE);
    let text_w = wide(text);
    unsafe {
        MessageBoxW(hwnd, text_w.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
    }
}

enum FilePick {
    Cancelled,
    Loaded(Schedule),
    Failed(String),
}

/// Native file chooser. The returned buffer is UTF-16; the real path is built
/// with OsString::from_wide, and the file is opened only through that path.
unsafe fn pick_schedule_file(parent: HWND) -> FilePick {
    let mut buffer = vec![0u16; 32768];
    let filter = wide("Расписания W-Clock (*.json)\0*.json\0Все файлы (*.*)\0*.*\0");
    let title = wide("Выберите файл расписания W-Clock");
    let extension = wide("json");
    let mut ofn: OPENFILENAMEW = zeroed();
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = parent;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.nFilterIndex = 1;
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.lpstrDefExt = extension.as_ptr();
    ofn.Flags = OFN_EXPLORER
        | OFN_FILEMUSTEXIST
        | OFN_PATHMUSTEXIST
        | OFN_NOCHANGEDIR
        | OFN_HIDEREADONLY;
    if GetOpenFileNameW(&mut ofn) == 0 {
        let code = CommDlgExtendedError();
        if code == 0 {
            return FilePick::Cancelled;
        }
        return FilePick::Failed(format!(
            "Диалог выбора файла завершился ошибкой (код {code})."
        ));
    }
    let length = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    let path = path_from_wide(&buffer[..length]);
    if path.as_os_str().is_empty() {
        return FilePick::Cancelled;
    }
    match read_schedule_file(&path) {
        Ok(schedule) => FilePick::Loaded(schedule),
        Err(error) => FilePick::Failed(error),
    }
}

/// Native system color picker for one ring. Cancellation is silent; a real
/// dialog error (non-zero CommDlgExtendedError) is explained.
unsafe fn choose_color(hwnd: HWND, dialog: *mut Dialog, initial: COLORREF) -> Option<COLORREF> {
    let mut custom = (*dialog).custom_colors;
    let mut chooser: CHOOSECOLORW = zeroed();
    chooser.lStructSize = size_of::<CHOOSECOLORW>() as u32;
    chooser.hwndOwner = hwnd;
    chooser.rgbResult = initial;
    chooser.lpCustColors = custom.as_mut_ptr();
    chooser.Flags = CC_FULLOPEN | CC_RGBINIT;
    (*dialog).busy = true;
    let chosen = ChooseColorW(&mut chooser);
    (*dialog).busy = false;
    if chosen == 0 {
        let code = CommDlgExtendedError();
        if code != 0 {
            show_error(
                hwnd,
                &format!("Диалог выбора цвета завершился ошибкой (код {code})."),
            );
        }
        return None;
    }
    (*dialog).custom_colors = custom;
    Some(chooser.rgbResult)
}

/// Preview one draft edit, then either adopt it or roll the draft back to the
/// previous value. No Rust reference is held across preview_rings or the
/// error message box: the state is addressed through the raw dialog pointer
/// and copied out where needed, so a re-entrant message can never alias &mut.
unsafe fn preview_edit(hwnd: HWND, edit: Edit) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    let previous = (*dialog).draft.clone();
    let calendar = (*dialog).calendar.clone();
    let order = (*dialog).order.clone();
    let rows = ordered_rows(&previous, calendar.as_ref(), &order);
    let selection = (*dialog).selected.and_then(|index| rows.get(index).copied());
    let local_selected = match selection {
        Some(RingSelection::Local(index)) => Some(index),
        _ if matches!(edit, Edit::Add(_)) => None,
        _ => {
            sync_controls(hwnd);
            return;
        }
    };
    let Some(change) = apply_edit(&previous, local_selected, &edit) else {
        sync_controls(hwnd);
        return;
    };
    if change.list == previous {
        (*dialog).selected = change
            .selected
            .and_then(|local| rows.iter().position(|s| *s == RingSelection::Local(local)));
        sync_controls(hwnd);
        return;
    }
    // The unified order follows local edits: a removed token vanishes without
    // disturbing the neighbours, an added ring lands at the end. Replacing a
    // file keeps the ring's slot even though its content hash (token) changes.
    let old_tokens = super::local_ring_order_tokens(&previous);
    let new_tokens = super::local_ring_order_tokens(&change.list);
    let mut next_order = normalize_ring_order(&change.list, calendar.as_ref(), &order);
    if let (Edit::Replace(_), Some(RingSelection::Local(old_index))) = (&edit, selection) {
        if let (Some(old_token), Some(new_token)) =
            (old_tokens.get(old_index), new_tokens.get(old_index))
        {
            if let Some(position) = order.iter().position(|token| token == old_token) {
                if let Some(now) = next_order.iter().position(|token| token == new_token) {
                    let token = next_order.remove(now);
                    next_order.insert(position.min(next_order.len()), token);
                }
            }
        }
    }
    let next_rows = ordered_rows(&change.list, calendar.as_ref(), &next_order);
    let next_selected = change
        .selected
        .and_then(|local| next_rows.iter().position(|s| *s == RingSelection::Local(local)));
    (*dialog).busy = true;
    let owner = (*dialog).owner;
    // Pass the dialog's own calendar draft explicitly: the preview must use
    // exactly the drafts this dialog currently owns, never a shell snapshot.
    match super::preview_rings_with_appearance(
        owner,
        &change.list,
        calendar.as_ref(),
        Some(&next_order),
    ) {
        Ok(()) => {
            if (*dialog).done {
                (*dialog).busy = false;
                return;
            }
            let warnings = compute_warnings(&change.list);
            (*dialog).draft = change.list;
            (*dialog).warnings = warnings;
            (*dialog).order = next_order;
            (*dialog).selected = next_selected;
            (*dialog).busy = false;
            refresh_list(hwnd);
        }
        Err(error) => {
            // The failed candidate never became the draft. Preview the
            // unchanged previous draft again so the clock frame and preview
            // state agree with the rolled-back draft.
            let restored = super::preview_rings_with_appearance(
                owner,
                &previous,
                calendar.as_ref(),
                Some(&order),
            );
            let mut message = format!(
                "Изменение не принято:\n{error}\n\nЧерновик возвращён к предыдущему состоянию."
            );
            if let Err(restore_error) = restored {
                message.push_str(&format!(
                    "\n\nНе удалось вернуть прежний предпросмотр: {restore_error}"
                ));
            }
            // busy stays true while the modal box is up; the controls that
            // auto-toggled (check box, combobox) are restored after it closes.
            show_error(hwnd, &message);
            (*dialog).busy = false;
            sync_controls(hwnd);
        }
    }
}

/// Preview one colour/thickness edit of a calendar row together with the
/// current local draft. On any error the previous calendar draft and frame
/// stay and the message explains why the value was not accepted.
unsafe fn preview_calendar_edit(hwnd: HWND, selection: RingSelection, edit: Edit) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    let previous = (*dialog).draft.clone();
    let order = (*dialog).order.clone();
    let Some(previous_calendar) = (*dialog).calendar.clone() else {
        sync_controls(hwnd);
        return;
    };
    let Some(next_calendar) = apply_calendar_edit(&previous_calendar, selection, &edit) else {
        sync_controls(hwnd);
        return;
    };
    if next_calendar == previous_calendar {
        sync_controls(hwnd);
        return;
    }
    (*dialog).busy = true;
    let owner = (*dialog).owner;
    match super::preview_rings_with_appearance(owner, &previous, Some(&next_calendar), Some(&order)) {
        Ok(()) => {
            if (*dialog).done {
                (*dialog).busy = false;
                return;
            }
            (*dialog).calendar = Some(next_calendar);
            (*dialog).busy = false;
            refresh_list(hwnd);
        }
        Err(error) => {
            // The failed candidate never became the draft: keep the previous
            // accepted calendar draft and preview it again with the local one.
            let restored = super::preview_rings_with_appearance(
                owner,
                &previous,
                Some(&previous_calendar),
                Some(&order),
            );
            let mut message = format!(
                "Изменение не принято:\n{error}\n\nЧерновик возвращён к предыдущему состоянию."
            );
            if let Err(restore_error) = restored {
                message.push_str(&format!(
                    "\n\nНе удалось вернуть прежний предпросмотр: {restore_error}"
                ));
            }
            show_error(hwnd, &message);
            (*dialog).busy = false;
            sync_controls(hwnd);
        }
    }
}

unsafe fn on_add(hwnd: HWND) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    (*dialog).busy = true;
    let picked = pick_schedule_file(hwnd);
    (*dialog).busy = false;
    if (*dialog).done {
        return;
    }
    match picked {
        FilePick::Cancelled => {}
        FilePick::Failed(message) => show_error(hwnd, &message),
        FilePick::Loaded(schedule) => preview_edit(hwnd, Edit::Add(schedule)),
    }
}

unsafe fn on_replace(hwnd: HWND) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    let replace_rows = ordered_rows(&(*dialog).draft, (*dialog).calendar.as_ref(), &(*dialog).order);
    let Some(selected) = (*dialog).selected.filter(|index| {
        matches!(replace_rows.get(*index), Some(RingSelection::Local(_)))
    }) else {
        sync_controls(hwnd);
        return;
    };
    (*dialog).busy = true;
    let picked = pick_schedule_file(hwnd);
    (*dialog).busy = false;
    if (*dialog).done {
        return;
    }
    match picked {
        FilePick::Cancelled => {}
        FilePick::Failed(message) => show_error(hwnd, &message),
        FilePick::Loaded(schedule) => {
            if (*dialog).selected == Some(selected) {
                preview_edit(hwnd, Edit::Replace(schedule));
            }
        }
    }
}

unsafe fn on_color(hwnd: HWND) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    let calendar = (*dialog).calendar.clone();
    let order = (*dialog).order.clone();
    let rows = ordered_rows(&(*dialog).draft, calendar.as_ref(), &order);
    let Some(selected) = (*dialog).selected.filter(|index| *index < rows.len()) else {
        sync_controls(hwnd);
        return;
    };
    let Some(selection) = rows.get(selected).copied() else {
        sync_controls(hwnd);
        return;
    };
    let initial = match selection {
        RingSelection::Local(index) => {
            colorref_from_hex(&(&(*dialog).draft.rings)[index].color).unwrap_or(0)
        }
        RingSelection::Yandex(index) => match calendar.as_ref() {
            Some(calendar) => colorref_from_rgb(calendar.collections[index].style.color),
            None => return,
        },
        RingSelection::Google(index) => match calendar.as_ref() {
            Some(calendar) => colorref_from_rgb(calendar.google_collections[index].style.color),
            None => return,
        },
    };
    let Some(rgb) = choose_color(hwnd, dialog, initial) else {
        return;
    };
    if (*dialog).done || (*dialog).selected != Some(selected) {
        return;
    }
    let hex = hex_from_colorref(rgb);
    match selection {
        RingSelection::Local(index) => {
            let same_color = (&(*dialog).draft.rings)
                .get(index)
                .is_some_and(|ring| ring.color.eq_ignore_ascii_case(&hex));
            if same_color {
                return;
            }
            preview_edit(hwnd, Edit::SetColor(hex));
        }
        RingSelection::Yandex(index) => {
            let same_color = (*dialog)
                .calendar
                .as_ref()
                .and_then(|calendar| calendar.collections.get(index))
                .is_some_and(|row| row.style.color == rgb_from_colorref(rgb));
            if same_color {
                return;
            }
            preview_calendar_edit(hwnd, selection, Edit::SetColor(hex));
        }
        RingSelection::Google(index) => {
            let same_color = (*dialog)
                .calendar
                .as_ref()
                .and_then(|calendar| calendar.google_collections.get(index))
                .is_some_and(|row| row.style.color == rgb_from_colorref(rgb));
            if same_color {
                return;
            }
            preview_calendar_edit(hwnd, selection, Edit::SetColor(hex));
        }
    }
}

unsafe fn on_thickness_changed(hwnd: HWND) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    let selection = SendMessageW((*dialog).controls.thickness, CB_GETCURSEL, 0, 0);
    if selection < 0 {
        sync_controls(hwnd);
        return;
    }
    let Some(thickness) = thickness_from_combo_index(selection as usize) else {
        sync_controls(hwnd);
        return;
    };
    let calendar = (*dialog).calendar.clone();
    let order = (*dialog).order.clone();
    let rows = ordered_rows(&(*dialog).draft, calendar.as_ref(), &order);
    let selection = (*dialog).selected.and_then(|index| rows.get(index).copied());
    match selection {
        Some(RingSelection::Local(_)) => preview_edit(hwnd, Edit::SetThickness(thickness)),
        Some(selection) => preview_calendar_edit(hwnd, selection, Edit::SetThickness(thickness)),
        None => sync_controls(hwnd),
    }
}

unsafe fn on_countdown(hwnd: HWND) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    let checked = SendMessageW((*dialog).controls.countdown, BM_GETCHECK, 0, 0)
        == BST_CHECKED as LRESULT;
    let rows = ordered_rows(&(*dialog).draft, (*dialog).calendar.as_ref(), &(*dialog).order);
    let selected = (*dialog).selected.and_then(|index| rows.get(index).copied()).and_then(|selection| {
        match selection {
            RingSelection::Local(index) => Some(index),
            _ => None,
        }
    });
    let Some(selected) = selected else {
        sync_controls(hwnd);
        return;
    };
    if checked {
        if (&(*dialog).draft.rings)[selected].visible {
            preview_edit(hwnd, Edit::SetCountdown(Some(selected)));
        } else {
            sync_controls(hwnd);
        }
    } else if (*dialog).draft.countdown == Some(selected) {
        preview_edit(hwnd, Edit::SetCountdown(None));
    } else {
        sync_controls(hwnd);
    }
}

/// Bounded wait for the receipt of this exact appearance request id. The
/// coordinator accepts commands asynchronously, so Ok(()) of set_appearance is
/// only a queued command, never a success. Queued messages keep flowing (the
/// main window's view notifications arrive through them); the dialog is busy
/// and cannot be closed while waiting. A timeout or a missing view is an error,
/// never a success, and the dialog stays open for a safe retry.
const CALENDAR_APPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// What one pumped message did while waiting for the receipt.
enum PumpedMessage {
    Handled,
    Empty,
    Quit,
}

unsafe fn pump_message(hwnd: HWND) -> PumpedMessage {
    let mut message: MSG = zeroed();
    if PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) == 0 {
        return PumpedMessage::Empty;
    }
    if message.message == WM_QUIT {
        // Never swallow a quit: put it back for the dialog's outer loop so it
        // can end the modal loop instead of spinning here until the timeout.
        PostQuitMessage(message.wParam as i32);
        return PumpedMessage::Quit;
    }
    if IsDialogMessageW(hwnd, &message) == 0 {
        TranslateMessage(&message);
        DispatchMessageW(&message);
    }
    PumpedMessage::Handled
}

/// Result of waiting for the receipt of the exact appearance request.
enum ReceiptWait {
    Confirmed,
    Failed(String),
    /// The thread received WM_QUIT (re-posted for the outer modal loop).
    Quit,
}

unsafe fn wait_for_calendar_receipt(hwnd: HWND, request: u64) -> ReceiptWait {
    let deadline = Instant::now() + CALENDAR_APPLY_TIMEOUT;
    loop {
        if let Some(outcome) = super::rings_calendar_apply_receipt(request) {
            return match outcome {
                Ok(()) => ReceiptWait::Confirmed,
                Err(error) => ReceiptWait::Failed(error),
            };
        }
        if Instant::now() >= deadline {
            return ReceiptWait::Failed(format!(
                "Сохранение оформления календарей не подтверждено за {} с: координатор календарей не ответил. Черновик остался открытым — повторите «Применить».",
                CALENDAR_APPLY_TIMEOUT.as_secs()
            ));
        }
        loop {
            match pump_message(hwnd) {
                PumpedMessage::Handled => continue,
                PumpedMessage::Empty => break,
                PumpedMessage::Quit => return ReceiptWait::Quit,
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn calendar_apply_error(local_changed: bool, error: &str) -> String {
    let headline = if local_changed {
        "Локальные расписания сохранены, но оформление календарей не применено"
    } else {
        "Оформление календарей не применено"
    };
    format!(
        "{headline}:\n\n{error}\n\nЧерновик календарей остался открытым — повторите «Применить». Если локальные расписания уже были записаны (сейчас или ранее), «Отмена» закроет окно, но не откатит их: расписания и оформление календарей сохраняются раздельно."
    )
}

/// Apply saves the local list (only when it changed), then queues the calendar
/// appearance update and waits for the receipt of its exact request id. Any
/// error keeps the dialog open with the draft intact; a confirmed receipt
/// closes it; WM_QUIT aborts the wait without claiming success.
unsafe fn apply_draft(hwnd: HWND) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    (*dialog).busy = true;
    let draft = (*dialog).draft.clone();
    let calendar = (*dialog).calendar.clone();
    let owner = (*dialog).owner;

    let local_changed = match super::commit_rings_if_changed(owner, &draft) {
        Ok(changed) => changed,
        Err(error) => {
            (*dialog).busy = false;
            show_error(
                hwnd,
                &format!(
                    "Не удалось применить изменения:\n\n{error}\n\nСохранённый набор не изменён; черновик остался открытым."
                ),
            );
            sync_controls(hwnd);
            return;
        }
    };

    // The unified order is part of the same Apply. It is written only when it
    // differs from the saved order; an error is shown, never reported as success.
    let order_to_save = (*dialog).order.clone();
    if let Err(error) = super::commit_ring_order_if_changed(&order_to_save) {
        (*dialog).busy = false;
        show_error(
            hwnd,
            &format!(
                "Не удалось применить порядок колец:\n\n{error}\n\nЧерновик остался открытым; повторите «Применить»."
            ),
        );
        sync_controls(hwnd);
        return;
    }

    if let Some(calendar) = calendar {
        match super::rings_calendar_apply_start(&calendar) {
            Ok(None) => {}
            Ok(Some(request)) => match wait_for_calendar_receipt(hwnd, request) {
                ReceiptWait::Confirmed => {
                    (*dialog).busy = false;
                    close_dialog(hwnd);
                    return;
                }
                ReceiptWait::Failed(error) => {
                    (*dialog).busy = false;
                    show_error(hwnd, &calendar_apply_error(local_changed, &error));
                    sync_controls(hwnd);
                    return;
                }
                ReceiptWait::Quit => {
                    // The application is shutting down. Claim neither success
                    // nor a modal error; the re-posted WM_QUIT ends the outer
                    // modal loop at once, without waiting for the timeout.
                    (*dialog).busy = false;
                    return;
                }
            },
            Err(error) => {
                (*dialog).busy = false;
                show_error(hwnd, &calendar_apply_error(local_changed, &error));
                sync_controls(hwnd);
                return;
            }
        }
    }
    (*dialog).busy = false;
    close_dialog(hwnd);
}

/// Cancel, Esc and the close box all take the same path: destroy without
/// commit. The show loop notices WM_DESTROY through Dialog::done.
unsafe fn close_dialog(hwnd: HWND) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    (*dialog).busy = true;
    DestroyWindow(hwnd);
    (*dialog).busy = false;
}

/// Toggle visibility of the row under one listbox index through the SAME
/// immediate-preview path as every other draft edit. Local goes through
/// Edit::ToggleVisible; a calendar row flips only its draft.visible (never the
/// subscription). A refused preview rolls the value back and explains why.
unsafe fn toggle_visibility_at_row(hwnd: HWND, row_index: usize) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    let rows = ordered_rows(&(*dialog).draft, (*dialog).calendar.as_ref(), &(*dialog).order);
    let Some(selection) = rows.get(row_index).copied() else {
        sync_controls(hwnd);
        return;
    };
    (*dialog).selected = Some(row_index);
    match selection {
        RingSelection::Local(_) => preview_edit(hwnd, Edit::ToggleVisible),
        _ => preview_calendar_edit(hwnd, selection, Edit::ToggleVisible),
    }
}

/// Pure move plan for one unified-order step. It swaps the concrete ROWS
/// (never just equal tokens): identical local schedules with different
/// colours/thicknesses share a token, and a token-only swap would be a no-op.
/// The next order is derived from the swapped row identities (position in the
/// old row vector), the local list is reordered to the new relative local
/// order with the countdown following its ring. None = no selection / edge.
pub(crate) fn plan_ring_move(
    list: &ScheduleList,
    calendar: Option<&CalendarAppearanceDraft>,
    order: &[String],
    selected: usize,
    delta: isize,
) -> Option<(ScheduleList, Vec<String>, usize)> {
    let rows = ordered_rows(list, calendar, order);
    if selected >= rows.len() {
        return None;
    }
    let target_signed = selected as isize + delta;
    if target_signed < 0 || target_signed as usize >= rows.len() {
        return None;
    }
    let target = target_signed as usize;
    if target == selected {
        return None;
    }
    let mut next_rows = rows.clone();
    next_rows.swap(selected, target);
    let mut next_order = Vec::with_capacity(rows.len());
    for selection in &next_rows {
        let old_position = rows.iter().position(|row| row == selection)?;
        next_order.push(order.get(old_position)?.clone());
    }
    let next_list = reorder_local_list_for_rows(list, &next_rows);
    Some((next_list, next_order, target))
}

/// Move the selected row one step in the ONE unified local+calendar order.
/// The order token list is swapped; the local ScheduleList is then reordered
/// to the new relative order of its tokens (countdown stays on the same
/// schedule). Any preview refusal restores the previous draft, order and frame.
unsafe fn move_selected_row(hwnd: HWND, delta: isize) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    let previous_draft = (*dialog).draft.clone();
    let previous_calendar = (*dialog).calendar.clone();
    let previous_order = (*dialog).order.clone();
    let rows = ordered_rows(&previous_draft, previous_calendar.as_ref(), &previous_order);
    let Some(selected) = (*dialog).selected.filter(|index| *index < rows.len()) else {
        sync_controls(hwnd);
        return;
    };
    // T-004 fix: a local ring's token hashes only its schedule content, so two
    // identical schedules with different colours/thicknesses share a token.
    // Swapping equal tokens would be a no-op. Swap the concrete ROWS instead
    // and rebuild the token order from those row identities.
    let Some((next_list, next_order, target)) = plan_ring_move(
        &previous_draft,
        previous_calendar.as_ref(),
        &previous_order,
        selected,
        delta,
    ) else {
        sync_controls(hwnd);
        return;
    };
    let next_warnings = compute_warnings(&next_list);
    (*dialog).busy = true;
    let owner = (*dialog).owner;
    match super::preview_rings_with_appearance(
        owner,
        &next_list,
        previous_calendar.as_ref(),
        Some(&next_order),
    ) {
        Ok(()) => {
            if (*dialog).done {
                (*dialog).busy = false;
                return;
            }
            (*dialog).draft = next_list;
            (*dialog).warnings = next_warnings;
            (*dialog).order = next_order;
            (*dialog).selected = Some(target);
            (*dialog).busy = false;
            refresh_list(hwnd);
        }
        Err(error) => {
            let restored = super::preview_rings_with_appearance(
                owner,
                &previous_draft,
                previous_calendar.as_ref(),
                Some(&previous_order),
            );
            let mut message = format!(
                "Перестановка не принята:\n{error}\n\nЧерновик возвращён к предыдущему состоянию."
            );
            if let Err(restore_error) = restored {
                message.push_str(&format!(
                    "\n\nНе удалось вернуть прежний предпросмотр: {restore_error}"
                ));
            }
            show_error(hwnd, &message);
            (*dialog).busy = false;
            sync_controls(hwnd);
        }
    }
}

unsafe fn on_command(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
    let _ = lparam;
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    let id = (wparam & 0xffff) as usize;
    let notification = ((wparam >> 16) & 0xffff) as u32;
    match id {
        ID_APPLY => {
            if notification == BN_CLICKED || notification == 0 {
                apply_draft(hwnd);
            }
        }
        ID_CANCEL => {
            if notification == BN_CLICKED || notification == 0 {
                close_dialog(hwnd);
            }
        }
        ID_LIST => match notification {
            LBN_SELCHANGE => {
                let selected = SendMessageW((*dialog).controls.list, LB_GETCURSEL, 0, 0);
                (*dialog).selected = if selected >= 0 {
                    Some(selected as usize)
                } else {
                    None
                };
                sync_controls(hwnd);
            }
            LBN_DBLCLK => on_replace(hwnd),
            _ => {}
        },
        ID_ADD => {
            if notification == BN_CLICKED {
                on_add(hwnd);
            }
        }
        ID_REPLACE => {
            if notification == BN_CLICKED {
                on_replace(hwnd);
            }
        }
        ID_DELETE => {
            if notification == BN_CLICKED {
                preview_edit(hwnd, Edit::Remove);
            }
        }
        ID_TOGGLE => {
            if notification == BN_CLICKED {
                if let Some(selected) = (*dialog).selected {
                    toggle_visibility_at_row(hwnd, selected);
                } else {
                    sync_controls(hwnd);
                }
            }
        }
        ID_UP => {
            if notification == BN_CLICKED {
                move_selected_row(hwnd, -1);
            }
        }
        ID_DOWN => {
            if notification == BN_CLICKED {
                move_selected_row(hwnd, 1);
            }
        }
        ID_GAP_DEC | ID_GAP_INC => {
            if notification == BN_CLICKED {
                let Some(calendar) = (*dialog).calendar.as_ref() else {
                    sync_controls(hwnd);
                    return;
                };
                let gap = calendar.appearance.gap;
                let next = if id == ID_GAP_DEC {
                    gap.checked_sub(1)
                } else {
                    (gap < MAX_RING_GAP).then_some(gap + 1)
                };
                match next {
                    Some(next) => {
                        preview_calendar_edit(hwnd, RingSelection::Local(0), Edit::SetGap(next))
                    }
                    None => sync_controls(hwnd),
                }
            }
        }
        ID_DAYS_INSIDE | ID_DAYS_OUTSIDE => {
            if notification == BN_CLICKED {
                let placement = if id == ID_DAYS_INSIDE {
                    WeekdaysPlacement::Inside
                } else {
                    WeekdaysPlacement::Outside
                };
                preview_calendar_edit(hwnd, RingSelection::Local(0), Edit::SetWeekdays(placement));
            }
        }
        ID_COLOR => {
            if notification == BN_CLICKED {
                on_color(hwnd);
            }
        }
        ID_THICKNESS => {
            if notification == CBN_SELCHANGE {
                on_thickness_changed(hwnd);
            }
        }
        ID_COUNTDOWN => {
            if notification == BN_CLICKED {
                on_countdown(hwnd);
            }
        }
        _ => {}
    }
}

unsafe fn on_get_minmaxinfo(hwnd: HWND, lparam: LPARAM) {
    let dialog = dialog_ptr(hwnd);
    let info = lparam as *mut MINMAXINFO;
    if dialog.is_null() || info.is_null() {
        return;
    }
    (*info).ptMinTrackSize.x = scale_dip(DIALOG_MIN_WIDTH_DIP, (*dialog).dpi);
    (*info).ptMinTrackSize.y = scale_dip(DIALOG_MIN_HEIGHT_DIP, (*dialog).dpi);
}

/// Recreate the font and place the dialog on the suggested physical rectangle.
unsafe fn on_dpi_changed(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() {
        return;
    }
    let new_dpi = (wparam & 0xffff) as u32;
    if new_dpi != 0 && new_dpi != (*dialog).dpi {
        let new_font = make_font(new_dpi);
        if !new_font.is_null() {
            for control in (*dialog).controls.all() {
                if !control.is_null() {
                    SendMessageW(control, WM_SETFONT, new_font as WPARAM, 1);
                }
            }
            let old_font = (*dialog).font;
            (*dialog).font = new_font;
            (*dialog).dpi = new_dpi;
            if !old_font.is_null() {
                DeleteObject(old_font);
            }
        } else {
            (*dialog).dpi = new_dpi;
        }
    }
    // Owner-drawn row height is DPI-scaled too: keep it in step with the font.
    let list_control = (*dialog).controls.list;
    if !list_control.is_null() {
        SendMessageW(list_control, LB_SETITEMHEIGHT, 0, ring_row_height((*dialog).dpi) as LPARAM);
    }
    let suggested = lparam as *const RECT;
    if !suggested.is_null() {
        let rect = *suggested;
        SetWindowPos(
            hwnd,
            null_mut(),
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// True when the dialog's warning pass was built for another local week.
fn week_refresh_needed(stored: Option<Date>, current: Option<Date>) -> bool {
    stored != current
}

/// Once a minute: if the local week changed while the dialog is open (for
/// example over Sunday midnight), recompute the per-index warnings for the
/// same draft and rebuild the rows. Draft and selection are unchanged.
unsafe fn refresh_warnings_if_week_changed(hwnd: HWND) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    let current = super::dialog_monday();
    if !week_refresh_needed((*dialog).week_monday, current) {
        return;
    }
    let list = (*dialog).draft.clone();
    let warnings = compute_warnings_for_week(&list, current);
    if (*dialog).done {
        return;
    }
    (*dialog).week_monday = current;
    (*dialog).warnings = warnings;
    refresh_list(hwnd);
}

// ---- owner-drawn unified list: checkbox, swatch, hit-test, subclass -----

const RING_ROW_HEIGHT_DIP: i32 = 24;
const RING_ROW_PAD_DIP: i32 = 4;
const RING_ROW_CHECK_DIP: i32 = 16;
const RING_ROW_GAP_DIP: i32 = 6;
const RING_ROW_SWATCH_DIP: i32 = 12;

pub(crate) fn ring_row_height(dpi: u32) -> i32 {
    scale_dip(RING_ROW_HEIGHT_DIP, dpi).max(1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RingRowRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl RingRowRect {
    fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RingRowLayout {
    check: RingRowRect,
    swatch: RingRowRect,
    text_left: i32,
}

fn ring_row_layout(dpi: u32, row_height: i32, scroll_x: i32) -> RingRowLayout {
    let pad = scale_dip(RING_ROW_PAD_DIP, dpi);
    let check = scale_dip(RING_ROW_CHECK_DIP, dpi);
    let gap = scale_dip(RING_ROW_GAP_DIP, dpi);
    let swatch = scale_dip(RING_ROW_SWATCH_DIP, dpi);
    let left = pad - scroll_x;
    let check_top = ((row_height - check) / 2).max(0);
    let swatch_top = ((row_height - swatch) / 2).max(0);
    let swatch_left = left + check + gap;
    RingRowLayout {
        check: RingRowRect { left, top: check_top, right: left + check, bottom: check_top + check },
        swatch: RingRowRect {
            left: swatch_left,
            top: swatch_top,
            right: swatch_left + swatch,
            bottom: swatch_top + swatch,
        },
        text_left: swatch_left + swatch + gap,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RingRowHit {
    Checkbox,
    Row,
    Outside,
}

/// Classify a point relative to the item's top-left corner. Only the checkbox
/// itself toggles visibility; the swatch and the text are the ordinary "select
/// this row" area. The horizontal scroll moves the checkbox out of sight.
pub(crate) fn ring_row_hit_test(dpi: u32, row_height: i32, scroll_x: i32, x: i32, y: i32) -> RingRowHit {
    if y < 0 || y >= row_height {
        return RingRowHit::Outside;
    }
    let layout = ring_row_layout(dpi, row_height, scroll_x);
    if layout.check.contains(x, y) {
        RingRowHit::Checkbox
    } else {
        RingRowHit::Row
    }
}

/// The current draft face (visibility + colour) of the row under one listbox
/// index; None when there is no draft row for it -> the row draws no checkbox.
pub(crate) fn ring_row_face(
    list: &ScheduleList,
    calendar: Option<&CalendarAppearanceDraft>,
    order: &[String],
    index: usize,
) -> Option<(bool, [u8; 3])> {
    let rows = ordered_rows(list, calendar, order);
    match *rows.get(index)? {
        RingSelection::Local(i) => {
            let ring = list.rings.get(i)?;
            Some((
                ring.visible,
                rgb_from_hex(&ring.color).unwrap_or([0x80, 0x80, 0x80]),
            ))
        }
        RingSelection::Yandex(i) => {
            let row = calendar?.collections.get(i)?;
            Some((row.visible, row.style.color))
        }
        RingSelection::Google(i) => {
            let row = calendar?.google_collections.get(i)?;
            Some((row.visible, row.style.color))
        }
    }
}

unsafe fn ring_row_text(dialog: *mut Dialog, index: usize) -> Option<String> {
    let rows = ordered_rows(&(*dialog).draft, (*dialog).calendar.as_ref(), &(*dialog).order);
    let selection = *rows.get(index)?;
    match selection {
        RingSelection::Local(i) => {
            Some(item_text_numbered(&(*dialog).draft, i, index + 1, &(*dialog).warnings))
        }
        RingSelection::Yandex(i) => {
            let calendar = (*dialog).calendar.as_ref()?;
            let label = (&(*dialog).calendar_labels).get(i)?;
            let row = calendar.collections.get(i)?;
            Some(calendar_item_text(index + 1, label, row.visible, row.style))
        }
        RingSelection::Google(i) => {
            let calendar = (*dialog).calendar.as_ref()?;
            let label_index = calendar.collections.len() + i;
            let label = (&(*dialog).calendar_labels).get(label_index)?;
            let row = calendar.google_collections.get(i)?;
            Some(calendar_item_text(index + 1, label, row.visible, row.style))
        }
    }
}

/// WM_DRAWITEM for the owner-drawn unified list. A missing or stale index
/// paints only the background (no checkbox, no swatch).
unsafe fn draw_ring_item(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    let d = dialog_ptr(hwnd);
    if d.is_null() || lparam == 0 {
        return 0;
    }
    let item = &*(lparam as *const DRAWITEMSTRUCT);
    if item.CtlType != ODT_LISTBOX || item.CtlID != ID_LIST as u32 {
        return 0;
    }
    if item.hwndItem != (*d).controls.list {
        return 0;
    }
    let hdc = item.hDC;
    if hdc.is_null() {
        return 1;
    }
    let selected = (item.itemState & ODS_SELECTED) != 0;
    let disabled = (item.itemState & ODS_DISABLED) != 0;
    let rect = item.rcItem;
    let background = GetSysColor(if selected { COLOR_HIGHLIGHT } else { COLOR_WINDOW });
    let brush = CreateSolidBrush(background);
    if !brush.is_null() {
        FillRect(hdc, &rect, brush);
        DeleteObject(brush as HGDIOBJ);
    }
    let index = item.itemID as usize;
    let Some(text) = ring_row_text(d, index) else {
        return 1;
    };
    let Some((visible, color)) = ring_row_face(
        &(*d).draft,
        (*d).calendar.as_ref(),
        &(*d).order,
        index,
    ) else {
        return 1;
    };
    let dpi = (*d).dpi;
    let row_height = rect.bottom - rect.top;
    let scroll_x = GetScrollPos(item.hwndItem, SB_HORZ);
    let layout = ring_row_layout(dpi, row_height, scroll_x);
    let swatch = RECT {
        left: rect.left + layout.swatch.left,
        top: rect.top + layout.swatch.top,
        right: rect.left + layout.swatch.right,
        bottom: rect.top + layout.swatch.bottom,
    };
    let swatch_brush = CreateSolidBrush(colorref_from_rgb(color));
    if !swatch_brush.is_null() {
        FillRect(hdc, &swatch, swatch_brush);
        DeleteObject(swatch_brush as HGDIOBJ);
    }
    let frame_brush = CreateSolidBrush(GetSysColor(if selected {
        COLOR_HIGHLIGHTTEXT
    } else {
        COLOR_WINDOWTEXT
    }));
    if !frame_brush.is_null() {
        FrameRect(hdc, &swatch, frame_brush);
        DeleteObject(frame_brush as HGDIOBJ);
    }
    let mut check_rect = RECT {
        left: rect.left + layout.check.left,
        top: rect.top + layout.check.top,
        right: rect.left + layout.check.right,
        bottom: rect.top + layout.check.bottom,
    };
    let mut flags: u32 = DFCS_BUTTONCHECK;
    if visible {
        flags |= DFCS_CHECKED;
    }
    if disabled {
        flags |= DFCS_INACTIVE;
    }
    DrawFrameControl(hdc, &mut check_rect, DFC_BUTTON, flags);
    let mut text_rect = RECT {
        left: rect.left + layout.text_left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };
    SetBkMode(hdc, BK_TRANSPARENT);
    SetTextColor(
        hdc,
        GetSysColor(if selected {
            COLOR_HIGHLIGHTTEXT
        } else if disabled {
            COLOR_GRAYTEXT
        } else {
            COLOR_WINDOWTEXT
        }),
    );
    let text_w = wide(&text);
    DrawTextW(
        hdc,
        text_w.as_ptr(),
        -1,
        &mut text_rect,
        DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
    1
}

/// The listbox index whose checkbox is under this WM_LBUTTONDOWN lparam, or
/// None (text, swatch, empty area, stale index). Uses LB_ITEMFROMPOINT and
/// LB_GETITEMRECT of the concrete listbox, never the keyboard selection.
unsafe fn ring_checkbox_index_at(dialog: *mut Dialog, list: HWND, lparam: LPARAM) -> Option<usize> {
    let packed = SendMessageW(list, LB_ITEMFROMPOINT, 0, lparam) as u32;
    if (packed >> 16) != 0 {
        return None;
    }
    let index = (packed & 0xffff) as usize;
    let mut rect: RECT = zeroed();
    if SendMessageW(list, LB_GETITEMRECT, index, &mut rect as *mut RECT as LPARAM) == 0 {
        return None;
    }
    let x = (lparam & 0xffff) as u16 as i16 as i32;
    let y = ((lparam >> 16) & 0xffff) as u16 as i16 as i32;
    if x < rect.left || x >= rect.right || y < rect.top || y >= rect.bottom {
        return None;
    }
    let row_height = rect.bottom - rect.top;
    let scroll_x = GetScrollPos(list, SB_HORZ);
    if ring_row_hit_test((*dialog).dpi, row_height, scroll_x, x - rect.left, y - rect.top)
        != RingRowHit::Checkbox
    {
        return None;
    }
    Some(index)
}

/// Subclass of the owner-drawn unified list. Everything is forwarded to the
/// original LISTBOX procedure; only a left click on a checkbox and Space on the
/// selected row additionally toggle that row's draft visibility.
unsafe extern "system" fn ring_list_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let parent = GetParent(hwnd);
    let dialog = if parent.is_null() { null_mut() } else { dialog_ptr(parent) };
    if dialog.is_null() {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    let old = (*dialog).list_proc;
    if old == 0 || old == -1 {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    let previous: WNDPROC = std::mem::transmute(old);
    match message {
        WM_LBUTTONDOWN => {
            let hit = ring_checkbox_index_at(dialog, hwnd, lparam);
            let result = CallWindowProcW(previous, hwnd, message, wparam, lparam);
            if let Some(index) = hit {
                if IsWindow(parent) != 0 {
                    toggle_visibility_at_row(parent, index);
                }
            }
            result
        }
        WM_KEYDOWN if wparam == VK_SPACE as usize => {
            let result = CallWindowProcW(previous, hwnd, message, wparam, lparam);
            let index = SendMessageW(hwnd, LB_GETCURSEL, 0, 0) as isize;
            if index >= 0 && IsWindow(parent) != 0 {
                toggle_visibility_at_row(parent, index as usize);
            }
            result
        }
        _ => CallWindowProcW(previous, hwnd, message, wparam, lparam),
    }
}

unsafe extern "system" fn dialog_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_NCCREATE => {
            let create = lparam as *const CREATESTRUCTW;
            if create.is_null() {
                return 0;
            }
            let dialog = (*create).lpCreateParams as *mut Dialog;
            if dialog.is_null() {
                return 0;
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, dialog as isize);
            (*dialog).hwnd = hwnd;
            1
        }
        WM_CREATE => {
            let dialog = dialog_ptr(hwnd);
            if dialog.is_null() {
                return -1;
            }
            match initialize_dialog(dialog) {
                Ok(()) => 0,
                Err(error) => {
                    (*dialog).creation_error = Some(error);
                    -1
                }
            }
        }
        WM_SIZE => {
            layout_dialog(hwnd);
            0
        }
        WM_TIMER => {
            if wparam == TIMER_WEEK_CHECK {
                refresh_warnings_if_week_changed(hwnd);
            }
            0
        }
        WM_DPICHANGED => {
            on_dpi_changed(hwnd, wparam, lparam);
            0
        }
        WM_GETMINMAXINFO => {
            on_get_minmaxinfo(hwnd, lparam);
            0
        }
        WM_DRAWITEM => draw_ring_item(hwnd, lparam),
        WM_MEASUREITEM => {
            let d = dialog_ptr(hwnd);
            let item = lparam as *mut MEASUREITEMSTRUCT;
            if !d.is_null()
                && !item.is_null()
                && (*item).CtlType == ODT_LISTBOX
                && (*item).CtlID == ID_LIST as u32
            {
                (*item).itemHeight = ring_row_height((*d).dpi) as u32;
                1
            } else {
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
        }
        WM_COMMAND => {
            on_command(hwnd, wparam, lparam);
            0
        }
        WM_CLOSE => {
            close_dialog(hwnd);
            0
        }
        WM_KEYDOWN if wparam == VK_ESCAPE as usize => {
            close_dialog(hwnd);
            0
        }
        WM_CTLCOLORSTATIC => {
            SetBkMode(wparam as HDC, BK_TRANSPARENT);
            GetSysColorBrush(COLOR_BTNFACE) as LRESULT
        }
        WM_DESTROY => {
            let dialog = dialog_ptr(hwnd);
            if !dialog.is_null() {
                (*dialog).done = true;
            }
            0
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

// START_CONTRACT: show
//   PURPOSE: Run the native modal ring dialog over the draft; preview every accepted edit, roll back failures, commit only on Apply.
//   INPUTS: { owner: HWND - clock window that owns and is disabled by the dialog; initial: ScheduleList - editable draft; warnings: Vec<String> - per-index calendar warnings, empty string when clean; calendar_view: Option<Arc<CalendarView>> - the current immutable view whose calendar rings join the list (None keeps the old local-only window) }
//   OUTPUTS: { Result<(), String> - Ok for Apply success, Cancel, Esc or the close box; Err only when the dialog cannot be created or the message loop fails }
//   SIDE_EFFECTS: calls super::preview_rings_with_appearance(owner, draft, calendar) after each edit, saves the local list and queues the calendar appearance update only on Apply; disables the owner while open; never saves on Cancel.
// END_CONTRACT: show
pub(super) fn show(
    owner: HWND,
    initial: ScheduleList,
    warnings: Vec<String>,
    calendar_view: Option<Arc<CalendarView>>,
    ring_order: Vec<String>,
) -> Result<(), String> {
    // START_BLOCK_DIALOG_SETUP
    if let Err(error) = initial.validate() {
        return Err(format!("Некорректный черновик списка расписаний: {error}"));
    }
    let warnings = normalize_warnings(warnings, initial.len());
    // The calendar draft is always a fresh from_view of the current immutable
    // view: every collection gets a row with its saved style and visibility.
    // Without a view (or without any calendar) the window keeps its old shape.
    let (calendar, calendar_labels) = match calendar_view.as_deref() {
        Some(view) => {
            let draft = CalendarAppearanceDraft::from_view(view);
            let labels = calendar_row_labels(view);
            if !labels.is_empty() && labels.len() == calendar_row_count(Some(&draft)) {
                (Some(draft), labels)
            } else {
                (None, Vec::new())
            }
        }
        None => (None, Vec::new()),
    };
    let order = normalize_ring_order(&initial, calendar.as_ref(), &ring_order);
    let hinstance = unsafe { GetModuleHandleW(null()) };
    if hinstance.is_null() {
        return Err(format!(
            "GetModuleHandleW failed (GetLastError={})",
            unsafe { GetLastError() }
        ));
    }
    let class_name = wide(DIALOG_CLASS);
    let window_class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(dialog_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: null_mut(),
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: unsafe { GetSysColorBrush(COLOR_BTNFACE) },
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: null_mut(),
    };
    let atom = unsafe { RegisterClassExW(&window_class) };
    if atom == 0 {
        let error = unsafe { GetLastError() };
        if error != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!(
                "RegisterClassExW({DIALOG_CLASS}) failed (GetLastError={error})"
            ));
        }
    }
    let dpi = if !owner.is_null() {
        let value = unsafe { GetDpiForWindow(owner) };
        if value == 0 {
            96
        } else {
            value
        }
    } else {
        let value = unsafe { GetDpiForSystem() };
        if value == 0 {
            96
        } else {
            value
        }
    };
    let width = scale_dip(DIALOG_WIDTH_DIP, dpi);
    let height = scale_dip(DIALOG_HEIGHT_DIP, dpi);
    let (x, y) = unsafe { placement(owner, width, height) };
    let week_monday = super::dialog_monday();
    let dialog_pointer = Box::into_raw(Box::new(Dialog {
        hwnd: null_mut(),
        owner,
        hinstance,
        controls: Controls::empty(),
        draft: initial,
        warnings,
        week_monday,
        calendar,
        calendar_labels,
        order,
        selected: None,
        dpi,
        font: null_mut(),
        list_proc: 0,
        custom_colors: [0; 16],
        busy: false,
        done: false,
        creation_error: None,
    }));
    let owner_was_enabled = if owner.is_null() {
        false
    } else {
        unsafe { IsWindowEnabled(owner) != 0 }
    };
    let title = wide(DIALOG_TITLE);
    let ex_style = WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT;
    let style = WS_POPUP
        | WS_CAPTION
        | WS_SYSMENU
        | WS_THICKFRAME
        | WS_MINIMIZEBOX
        | WS_MAXIMIZEBOX
        | WS_CLIPCHILDREN;
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            x,
            y,
            width,
            height,
            owner,
            null_mut(),
            hinstance,
            dialog_pointer as *const c_void,
        )
    };
    if hwnd.is_null() {
        let error = unsafe { GetLastError() };
        let (creation_error, font) = unsafe { ((*dialog_pointer).creation_error.clone(), (*dialog_pointer).font) };
        if !font.is_null() {
            unsafe {
                DeleteObject(font);
                (*dialog_pointer).font = null_mut();
            }
        }
        unsafe {
            drop(Box::from_raw(dialog_pointer));
        }
        return Err(creation_error.unwrap_or_else(|| {
            format!("CreateWindowExW failed (GetLastError={error})")
        }));
    }
    // Disable the owner only after the dialog exists (standard modal order), so
    // an owner-disabled flag can never leak into the newly created dialog.
    if !owner.is_null() {
        unsafe { EnableWindow(owner, 0) };
    }
    // END_BLOCK_DIALOG_SETUP
    let initial_focus = unsafe {
        let list = (*dialog_pointer).controls.list;
        if list.is_null() {
            (*dialog_pointer).controls.add
        } else {
            list
        }
    };
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        SetFocus(initial_focus);
        SetTimer(hwnd, TIMER_WEEK_CHECK, TIMER_WEEK_CHECK_MS, None);
    }
    // START_BLOCK_MODAL_LOOP
    let mut result: Result<(), String> = Ok(());
    let mut quit_code: Option<i32> = None;
    loop {
        if unsafe { (*dialog_pointer).done } {
            break;
        }
        let mut message: MSG = unsafe { zeroed() };
        let got = unsafe { GetMessageW(&mut message, null_mut(), 0, 0) };
        if got > 0 {
            let already_done = unsafe { (*dialog_pointer).done };
            let handled = if already_done {
                1
            } else {
                unsafe { IsDialogMessageW(hwnd, &message) }
            };
            if handled == 0 && !unsafe { (*dialog_pointer).done } {
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        } else if got == 0 {
            quit_code = Some(message.wParam as i32);
            break;
        } else {
            result = Err(format!(
                "GetMessageW failed (GetLastError={})",
                unsafe { GetLastError() }
            ));
            break;
        }
    }
    // END_BLOCK_MODAL_LOOP
    unsafe {
        if IsWindow(hwnd) != 0 {
            KillTimer(hwnd, TIMER_WEEK_CHECK);
            DestroyWindow(hwnd);
        }
        let font = (*dialog_pointer).font;
        if !font.is_null() {
            DeleteObject(font);
            (*dialog_pointer).font = null_mut();
        }
        if !owner.is_null() && owner_was_enabled {
            EnableWindow(owner, 1);
            SetForegroundWindow(owner);
        }
    }
    if let Some(code) = quit_code {
        unsafe { PostQuitMessage(code) };
    }
    unsafe {
        drop(Box::from_raw(dialog_pointer));
    }
    result
}

// ---- unit tests: pure draft rules, text, file limit, encoding --------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::time::{SystemTime, UNIX_EPOCH};
    use w_clock::schedule;
    use w_clock::schedule::FixedLocalOffset;

    fn list_of(names: &[&str]) -> ScheduleList {
        let mut list = ScheduleList::new();
        for name in names {
            let mut schedule = Schedule::deepseek();
            schedule.name = (*name).to_owned();
            list.add(schedule).unwrap();
        }
        list
    }

    #[test]
    fn sanitize_line_flattens_nul_and_line_breaks_only() {
        assert_eq!(sanitize_line("A\0B\nC\rD\tE"), "A B C D E");
        assert_eq!(sanitize_line("ёлка — 100% ✓"), "ёлка — 100% ✓");
        assert_eq!(sanitize_line("x\u{1}y"), "x y");
    }

    #[test]
    fn item_text_shows_number_appearance_marks_and_warning() {
        let mut list = list_of(&["Первый\0имя", "Второй"]);
        assert!(list.set_visible(1, false));
        list.set_thickness(0, 7).unwrap();
        list.set_color(0, "#AbCdEf").unwrap();
        let warnings = vec!["Год 2030 вне покрытия.".to_owned(), String::new()];
        let first = item_text(&list, 0, &warnings);
        assert!(first.starts_with("1. Первый имя"), "{first}");
        assert!(first.contains("отсчёт"), "{first}");
        assert!(first.contains("толщина 7"), "{first}");
        assert!(first.contains("#AbCdEf"), "{first}");
        assert!(first.contains("⚠ Год 2030 вне покрытия."), "{first}");
        assert!(!first.contains('\0'));
        assert!(!first.contains('\n'));
        let second = item_text(&list, 1, &warnings);
        assert!(second.starts_with("2. Второй"), "{second}");
        assert!(second.contains("скрыто"), "{second}");
        assert!(!second.contains("⚠"), "{second}");
        assert_eq!(item_text(&list, 2, &warnings), "");
    }

    #[test]
    fn warnings_are_aligned_to_the_draft_indexes() {
        assert_eq!(
            normalize_warnings(vec!["a".into(), "b".into(), "c".into()], 2),
            vec!["a".to_owned(), "b".to_owned()]
        );
        assert_eq!(
            normalize_warnings(vec!["a".into()], 3),
            vec!["a".to_owned(), String::new(), String::new()]
        );
        assert_eq!(normalize_warnings(Vec::new(), 0).len(), 0);
    }

    #[test]
    fn summary_covers_empty_and_non_empty_lists() {
        let empty = ScheduleList::new();
        assert!(summary_text(&empty).starts_with("Расписаний нет"));
        let list = list_of(&["Первый", "Второй"]);
        let summary = summary_text(&list);
        assert!(summary.contains("Расписаний: 2"), "{summary}");
        assert!(summary.contains("видимых: 2"), "{summary}");
        assert!(summary.contains("отсчёт: «Первый»"), "{summary}");
        let mut hidden = list.clone();
        assert!(hidden.set_visible(0, false));
        let summary = summary_text(&hidden);
        assert!(summary.contains("видимых: 1"), "{summary}");
        assert!(summary.contains("отсчёт: нет"), "{summary}");
    }

    #[test]
    fn many_rows_have_stable_one_based_numbers() {
        let mut list = ScheduleList::new();
        for index in 0..300u32 {
            let mut schedule = Schedule::deepseek();
            schedule.name = format!("Расписание {index}");
            list.add(schedule).unwrap();
        }
        let warnings = vec![String::new(); list.len()];
        assert_eq!(item_text(&list, 0, &warnings).split('.').next(), Some("1"));
        assert!(item_text(&list, 299, &warnings).starts_with("300. Расписание 299"));
        assert_eq!(list.len(), 300);
    }

    #[test]
    fn add_works_from_empty_and_selects_the_appended_ring() {
        let list = ScheduleList::new();
        let mut schedule = Schedule::deepseek();
        schedule.name = "Новое".to_owned();
        let change = apply_edit(&list, None, &Edit::Add(schedule)).unwrap();
        assert_eq!(change.list.len(), 1);
        assert_eq!(change.selected, Some(0));
        assert_eq!(change.list.rings[0].schedule.name, "Новое");
        assert_eq!(change.list.countdown, Some(0));
        // The original draft is untouched: every edit is a clone.
        assert!(list.is_empty());
    }

    #[test]
    fn replace_keeps_color_thickness_visibility_and_countdown() {
        let mut list = list_of(&["Первое"]);
        list.set_color(0, "#010203").unwrap();
        list.set_thickness(0, 8).unwrap();
        assert!(list.set_visible(0, false));
        let mut replacement = Schedule::deepseek();
        replacement.name = "Замена".to_owned();
        replacement.color = "#ffffff".to_owned();
        replacement.enabled = false;
        replacement.countdown = false;
        let change = apply_edit(&list, Some(0), &Edit::Replace(replacement)).unwrap();
        let ring = &change.list.rings[0];
        assert_eq!(ring.schedule.name, "Замена");
        assert_eq!(ring.color, "#010203");
        assert_eq!(ring.thickness, 8);
        assert!(!ring.visible);
        assert_eq!(change.list.countdown, None);
        assert_eq!(change.selected, Some(0));
    }

    #[test]
    fn remove_clears_the_countdown_and_keeps_a_neighbour_selected() {
        let mut list = list_of(&["A", "B", "C"]);
        list.set_countdown(Some(1)).unwrap();
        let change = apply_edit(&list, Some(1), &Edit::Remove).unwrap();
        assert_eq!(change.list.len(), 2);
        assert_eq!(change.list.rings[1].schedule.name, "C");
        assert_eq!(change.list.countdown, None);
        assert_eq!(change.selected, Some(1));
        let last = apply_edit(&change.list, Some(1), &Edit::Remove).unwrap();
        assert_eq!(last.selected, Some(0));
        let empty = apply_edit(&last.list, Some(0), &Edit::Remove).unwrap();
        assert!(empty.list.is_empty());
        assert_eq!(empty.selected, None);
        assert_eq!(empty.list.countdown, None);
    }

    #[test]
    fn move_follows_the_selected_ring_and_its_countdown() {
        let mut list = list_of(&["A", "B", "C"]);
        list.set_countdown(Some(1)).unwrap();
        let up = apply_edit(&list, Some(1), &Edit::MoveUp).unwrap();
        assert_eq!(up.selected, Some(0));
        assert_eq!(up.list.rings[0].schedule.name, "B");
        assert_eq!(up.list.countdown, Some(0));
        let down = apply_edit(&up.list, Some(0), &Edit::MoveDown).unwrap();
        assert_eq!(down.list.rings[1].schedule.name, "B");
        assert_eq!(down.list.countdown, Some(1));
        assert_eq!(down.selected, Some(1));
        assert!(apply_edit(&list, Some(0), &Edit::MoveUp).is_none());
        assert!(apply_edit(&list, Some(2), &Edit::MoveDown).is_none());
    }

    #[test]
    fn hiding_the_countdown_ring_clears_the_countdown_and_showing_does_not_reseed_it() {
        let mut list = list_of(&["A", "B"]);
        list.set_countdown(Some(0)).unwrap();
        let hidden = apply_edit(&list, Some(0), &Edit::ToggleVisible).unwrap();
        assert!(!hidden.list.rings[0].visible);
        assert_eq!(hidden.list.countdown, None);
        assert_eq!(hidden.selected, Some(0));
        let shown = apply_edit(&hidden.list, Some(0), &Edit::ToggleVisible).unwrap();
        assert!(shown.list.rings[0].visible);
        assert_eq!(shown.list.countdown, None);
    }

    #[test]
    fn countdown_edit_accepts_one_visible_ring_or_none() {
        let list = list_of(&["A", "B"]);
        let selected = apply_edit(&list, Some(1), &Edit::SetCountdown(Some(1))).unwrap();
        assert_eq!(selected.list.countdown, Some(1));
        assert_eq!(selected.selected, Some(1));
        let cleared = apply_edit(&selected.list, Some(1), &Edit::SetCountdown(None)).unwrap();
        assert_eq!(cleared.list.countdown, None);
        let mut hidden = list.clone();
        assert!(hidden.set_visible(1, false));
        assert!(apply_edit(&hidden, Some(1), &Edit::SetCountdown(Some(1))).is_none());
        assert!(apply_edit(&list, Some(1), &Edit::SetCountdown(Some(9))).is_none());
    }

    #[test]
    fn thickness_and_color_are_validated_and_range_limited() {
        let list = list_of(&["A"]);
        assert!(apply_edit(&list, Some(0), &Edit::SetThickness(0)).is_none());
        assert!(apply_edit(&list, Some(0), &Edit::SetThickness(17)).is_none());
        assert_eq!(thickness_from_combo_index(0), Some(1));
        assert_eq!(thickness_from_combo_index(15), Some(16));
        assert_eq!(thickness_from_combo_index(16), None);
        assert_eq!(
            apply_edit(&list, Some(0), &Edit::SetThickness(16)).unwrap().list.rings[0].thickness,
            16
        );
        let thick = apply_edit(&list, Some(0), &Edit::SetThickness(8)).unwrap();
        assert_eq!(thick.list.rings[0].thickness, 8);
        assert!(apply_edit(&list, Some(0), &Edit::SetColor("red".into())).is_none());
        let color = apply_edit(&list, Some(0), &Edit::SetColor("#a0b1c2".into())).unwrap();
        assert_eq!(color.list.rings[0].color, "#a0b1c2");
        assert!(apply_edit(&list, Some(5), &Edit::SetThickness(3)).is_none());
        assert!(apply_edit(&list, None, &Edit::SetThickness(3)).is_none());
    }

    #[test]
    fn system_colorref_roundtrips_rgb_in_bbggrr_order() {
        assert_eq!(colorref_from_hex("#112233"), Some(0x0033_2211));
        assert_eq!(hex_from_colorref(0x0033_2211), "#112233");
        assert_eq!(colorref_from_hex("nope"), None);
        assert_eq!(colorref_from_hex("#12345"), None);
        let roundtrip = hex_from_colorref(colorref_from_hex("#AbCdEf").unwrap());
        assert_eq!(roundtrip, "#abcdef");
    }

    #[test]
    fn read_schedule_stream_accepts_the_embedded_export() {
        let json = Schedule::deepseek().to_json();
        let schedule = read_schedule_stream(json.as_bytes()).unwrap();
        assert_eq!(schedule.name, "DeepSeek −50%");
        let error = read_schedule_stream("{}".as_bytes()).unwrap_err();
        assert!(error.contains("не является корректным расписанием"), "{error}");
    }

    #[test]
    fn read_schedule_stream_reads_at_most_max_plus_one_and_rejects_large_files() {
        let mut cursor = Cursor::new(vec![b' '; MAX_SCHEDULE_BYTES + 50]);
        let error = read_schedule_stream(&mut cursor).unwrap_err();
        assert!(error.contains("1 МиБ"), "{error}");
        assert_eq!(cursor.position() as usize, MAX_SCHEDULE_BYTES + 1);
        let exactly = Cursor::new(vec![b' '; MAX_SCHEDULE_BYTES]);
        let error = read_schedule_stream(exactly).unwrap_err();
        assert!(error.contains("не является корректным расписанием"), "{error}");
    }

    #[test]
    fn wide_paths_roundtrip_cyrillic_and_spaces() {
        let source = r"C:\Папка с пробелом\расписание — тест.json";
        let units: Vec<u16> = source.encode_utf16().collect();
        assert_eq!(path_from_wide(&units), PathBuf::from(source));
    }

    #[test]
    fn read_schedule_file_opens_a_real_utf16_path() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "w-clock-rings-dialog-{unique}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("расписание с пробелом.json");
        std::fs::write(&path, Schedule::deepseek().to_json()).unwrap();
        let schedule = read_schedule_file(&path).unwrap();
        assert_eq!(schedule.name, "DeepSeek −50%");
        let missing = dir.join("нет такого.json");
        let error = read_schedule_file(&missing).unwrap_err();
        assert!(error.contains("Не удалось открыть файл"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn coverage_warnings_match_indexes_and_name_an_uncovered_year() {
        let list = list_of(&["A", "B"]);
        let zone = FixedLocalOffset(180);
        let monday = schedule::week_monday(Date::new(2030, 1, 7).unwrap());
        let warnings = coverage_warnings(&list, monday, &zone);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("вне покрытия календаря"), "{:?}", warnings[0]);
        assert_eq!(warnings[0], warnings[1]);
        let covered = schedule::week_monday(Date::new(2026, 1, 5).unwrap());
        let clean = coverage_warnings(&list, covered, &zone);
        assert_eq!(clean.len(), 2);
        assert!(clean.iter().all(|warning| warning.is_empty()), "{clean:?}");
    }

    #[test]
    fn explicit_dialog_monday_drives_warnings_not_the_wall_clock() {
        let list = list_of(&["A", "B"]);
        let zone = FixedLocalOffset(180);
        let uncovered = schedule::week_monday(Date::new(2030, 1, 7).unwrap());
        let warnings = warnings_for_monday(&list, Some(uncovered), &zone);
        assert_eq!(warnings.len(), 2);
        assert!(
            warnings[0].contains("вне покрытия календаря"),
            "{:?}",
            warnings[0]
        );
        assert_eq!(warnings[0], warnings[1]);
        let covered = schedule::week_monday(Date::new(2026, 1, 5).unwrap());
        let clean = warnings_for_monday(&list, Some(covered), &zone);
        assert!(clean.iter().all(|warning| warning.is_empty()), "{clean:?}");
        assert_ne!(warnings, clean);
        assert_eq!(
            warnings_for_monday(&list, None, &zone),
            vec![String::new(), String::new()]
        );
    }

    #[test]
    fn compute_warnings_for_week_keeps_the_explicit_2030_warning() {
        let list = list_of(&["A"]);
        let uncovered = schedule::week_monday(Date::new(2030, 1, 7).unwrap());
        let warnings = compute_warnings_for_week(&list, Some(uncovered));
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("вне покрытия календаря"),
            "{:?}",
            warnings[0]
        );
    }

    #[test]
    fn a_new_monday_alone_requests_the_warning_refresh() {
        let first = schedule::week_monday(Date::new(2030, 1, 6).unwrap());
        let next = schedule::week_monday(Date::new(2030, 1, 13).unwrap());
        assert_ne!(first, next);
        assert!(!week_refresh_needed(Some(first), Some(first)));
        assert!(week_refresh_needed(Some(first), Some(next)));
        assert!(week_refresh_needed(None, Some(next)));
        assert!(week_refresh_needed(Some(first), None));
        assert!(!week_refresh_needed(None, None));
    }

    #[test]
    fn show_rejects_an_invalid_draft_before_touching_the_desktop() {
        let mut list = list_of(&["A"]);
        list.rings[0].thickness = 0;
        let error = show(null_mut(), list, vec![String::new()], None, Vec::new()).unwrap_err();
        assert!(error.contains("Некорректный черновик"), "{error}");
    }

    #[cfg(windows)]
    #[test]
    fn countdown_flag_is_a_button_created_by_the_real_children_builder() {
        use windows_sys::Win32::UI::Controls::BST_UNCHECKED;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetClassNameW, GetWindowLongPtrW, BM_CLICK, BS_TYPEMASK, GWL_STYLE,
        };

        unsafe {
            let hinstance = GetModuleHandleW(null());
            assert!(!hinstance.is_null());
            let static_class = wide("STATIC");
            let no_text = wide("");
            // A real STATIC parent created without WS_VISIBLE keeps its
            // WS_VISIBLE children off screen while they are exercised.
            let parent = CreateWindowExW(
                0,
                static_class.as_ptr(),
                no_text.as_ptr(),
                WS_POPUP,
                0,
                0,
                10,
                10,
                null_mut(),
                null_mut(),
                hinstance,
                null(),
            );
            assert!(
                !parent.is_null(),
                "CreateWindowExW(STATIC) failed (GetLastError={})",
                GetLastError()
            );
            assert_eq!(
                GetWindowLongPtrW(parent, GWL_STYLE) as u32 & WS_VISIBLE as u32,
                0
            );

            let font = make_font(96);
            assert!(!font.is_null());
            let dialog = Box::into_raw(Box::new(Dialog {
                hwnd: parent,
                owner: null_mut(),
                hinstance,
                controls: Controls::empty(),
                draft: ScheduleList::new(),
                warnings: Vec::new(),
                week_monday: None,
                calendar: None,
                calendar_labels: Vec::new(),
                order: Vec::new(),
                selected: None,
                dpi: 96,
                font,
                list_proc: 0,
                custom_colors: [0; 16],
                busy: false,
                done: false,
                creation_error: None,
            }));

            let created = create_children(dialog);
            assert!(created.is_ok(), "{created:?}");
            let countdown = (*dialog).controls.countdown;
            assert!(!countdown.is_null());

            let mut class_name = [0u16; 32];
            let length = GetClassNameW(countdown, class_name.as_mut_ptr(), class_name.len() as i32);
            assert!(length > 0);
            let class_name = String::from_utf16_lossy(&class_name[..length as usize]);
            assert!(
                class_name.eq_ignore_ascii_case("BUTTON"),
                "countdown class must be BUTTON, got {class_name}"
            );

            let style = GetWindowLongPtrW(countdown, GWL_STYLE) as u32;
            assert_eq!(
                style & BS_TYPEMASK as u32,
                BS_AUTOCHECKBOX as u32,
                "countdown button style {style:#x} must keep BS_AUTOCHECKBOX"
            );

            SendMessageW(countdown, BM_SETCHECK, BST_CHECKED as WPARAM, 0);
            assert_eq!(
                SendMessageW(countdown, BM_GETCHECK, 0, 0),
                BST_CHECKED as LRESULT
            );
            SendMessageW(countdown, BM_CLICK, 0, 0);
            assert_eq!(
                SendMessageW(countdown, BM_GETCHECK, 0, 0),
                BST_UNCHECKED as LRESULT
            );
            SendMessageW(countdown, BM_CLICK, 0, 0);
            assert_eq!(
                SendMessageW(countdown, BM_GETCHECK, 0, 0),
                BST_CHECKED as LRESULT
            );

            assert_ne!(DestroyWindow(parent), 0);
            assert_eq!(IsWindow(countdown), 0);
            DeleteObject(font);
            drop(Box::from_raw(dialog));
        }
    }

    // ---- C-CALENDAR-RING-EDITOR: mixed local + calendar rows ---------------

    fn calendar_test_view() -> CalendarView {
        use crate::calendar_sync::appearance::CalendarAppearance;
        use crate::calendar_sync::coordinator::{
            CollectionStatus, CollectionView, GoogleAccountView, GoogleCalendarView, ProfileView,
        };
        use crate::calendar_sync::google_store::GoogleAuthState;
        use crate::calendar_sync::identity::{
            GoogleAccountKey, GoogleCalendarId, GoogleSub, SessionGeneration,
        };
        use crate::calendar_sync::ProfileKey;

        let href = |path: &str| {
            url::Url::parse(&format!(
                "https://caldav.yandex.ru/calendars/alice%40example.test/{path}/"
            ))
            .unwrap()
        };
        let collection = |path: &str, name: Option<&str>, visible: bool| CollectionView {
            href: href(path),
            display_name: name.map(str::to_owned),
            selected: true,
            visible,
            forbidden: false,
            status: CollectionStatus::Ready,
            last_attempt_at: None,
            last_success_at: None,
            last_success_age: None,
            error: None,
            next_attempt_at: None,
            snapshot: None,
        };
        let google = |id: &str, name: &str, visible: bool| GoogleCalendarView {
            calendar_id: GoogleCalendarId::new(id).unwrap(),
            display_name: Some(name.to_owned()),
            primary: false,
            selected: true,
            visible,
            week: None,
            instances: Arc::from(Vec::new()),
            status: CollectionStatus::Ready,
            last_attempt_at: None,
            last_success_at: None,
            last_success_age: None,
            error: None,
            next_attempt_at: None,
        };
        CalendarView {
            version: 5,
            sampled_at: std::time::UNIX_EPOCH,
            zone: None,
            appearance: CalendarAppearance::default(),
            styles: Vec::new(),
            appearance_receipt: None,
            profiles: vec![ProfileView {
                key: ProfileKey::yandex("alice@example.test"),
                profile: None,
                principal: Some(
                    url::Url::parse(
                        "https://caldav.yandex.ru/principals/alice%40example.test/",
                    )
                    .unwrap(),
                ),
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
                collections: vec![
                    collection("main", Some("Рабочий\nкалендарь\0x"), true),
                    collection("personal", Some("Личный"), false),
                ],
            }],
            google_accounts: vec![GoogleAccountView {
                account: GoogleAccountKey::new(GoogleSub::new("secret-sub-value").unwrap()),
                session: SessionGeneration::new(2),
                calendars: vec![
                    google("secret-calendar-id-1", "Семья", true),
                    google("secret-calendar-id-2", "Отпуск", false),
                ],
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
            }],
            notice: None,
        }
    }

    #[test]
    fn calendar_rows_follow_locals_yandex_then_google_and_keep_labels_safe() {
        let view = calendar_test_view();
        let labels = calendar_row_labels(&view);
        assert_eq!(labels.len(), 4);
        assert_eq!(labels[0].provider, "Яндекс");
        assert_eq!(labels[0].name, "Рабочий календарь x");
        assert_eq!(labels[0].owner, "alice@example.test");
        assert_eq!(labels[1].provider, "Яндекс");
        assert_eq!(labels[1].name, "Личный");
        assert_eq!(labels[2].provider, "Google");
        assert_eq!(labels[2].name, "Семья");
        assert_eq!(labels[2].owner, "Google-аккаунт №1");
        assert_eq!(labels[3].name, "Отпуск");
        let all = labels
            .iter()
            .map(|row| format!("{} {} {}", row.provider, row.name, row.owner))
            .collect::<String>();
        for secret in [
            "secret-sub-value",
            "secret-calendar-id",
            "%40",
            "caldav.yandex.ru",
        ] {
            assert!(!all.contains(secret), "{secret} leaked: {all}");
        }
        assert!(labels
            .iter()
            .all(|row| !row.name.chars().any(|c| c.is_control())));
        // Number/position: after the local rows come all Yandex rows, then the
        // Google rows of the same from_view draft (same order as from_view).
        let draft = CalendarAppearanceDraft::from_view(&view);
        assert_eq!(draft.collections.len(), 2);
        assert_eq!(draft.google_collections.len(), 2);
        // from_view copies visibility as-is: hidden rows stay hidden (they are
        // marked "скрыт" and the shared preview does not draw them).
        assert!(draft.collections[0].visible && !draft.collections[1].visible);
        assert!(draft.google_collections[0].visible && !draft.google_collections[1].visible);
        let ordered_list = list_of(&["A", "B"]);
        let rows = ordered_rows(&ordered_list, Some(&draft), &[]);
        assert_eq!(rows.get(0), Some(&RingSelection::Local(0)));
        assert_eq!(rows.get(1), Some(&RingSelection::Local(1)));
        assert_eq!(rows.get(2), Some(&RingSelection::Yandex(0)));
        assert_eq!(rows.get(3), Some(&RingSelection::Yandex(1)));
        assert_eq!(rows.get(4), Some(&RingSelection::Google(0)));
        assert_eq!(rows.get(5), Some(&RingSelection::Google(1)));
        assert_eq!(rows.get(6), None);
        assert_eq!(ordered_rows(&ordered_list, None, &[]).get(2), None);
        assert_eq!(calendar_row_count(Some(&draft)), 4);
        assert_eq!(calendar_row_count(None), 0);

        let text = calendar_item_text(
            3,
            &labels[0],
            true,
            CalendarStyle::new([0x0a, 0x0b, 0x0c], 7),
        );
        assert!(
            text.starts_with(
                "3. Яндекс · Рабочий календарь x — alice@example.test  —  толщина 7 · #0a0b0c"
            ),
            "{text}"
        );
        assert!(!text.contains('\0'));
        assert!(!text.contains('\n'));
        let hidden = calendar_item_text(4, &labels[1], false, CalendarStyle::new([1, 2, 3], 1));
        assert!(hidden.contains("скрыт"), "{hidden}");
        assert!(hidden.contains("толщина 1"), "{hidden}");
        // The saved view is untouched: creating labels/rows changes nothing.
        assert_eq!(view.appearance, crate::calendar_sync::appearance::CalendarAppearance::default());
        assert!(view.profiles[0].collections[0].visible);
    }


    #[test]
    fn calendar_edit_targets_only_the_calendar_draft_and_validates_thickness() {
        let view = calendar_test_view();
        let draft = CalendarAppearanceDraft::from_view(&view);
        let list = list_of(&["A", "B"]);
        // A local selection is refused by a calendar edit; a local edit changes
        // only the local list and leaves the calendar draft untouched.
        assert!(apply_calendar_edit(&draft, RingSelection::Local(0), &Edit::SetThickness(8)).is_none());
        let local = apply_edit(&list, Some(0), &Edit::SetColor("#010203".into())).unwrap();
        assert_eq!(local.list.rings[0].color, "#010203");
        assert_eq!(draft, CalendarAppearanceDraft::from_view(&view));
        // Yandex row: colour and thickness change that draft row only.
        let recolored = apply_calendar_edit(
            &draft,
            RingSelection::Yandex(0),
            &Edit::SetColor("#a0b1c2".into()),
        )
        .unwrap();
        assert_eq!(recolored.collections[0].style.color, [0xa0, 0xb1, 0xc2]);
        assert_eq!(
            recolored.collections[0].style.thickness,
            draft.collections[0].style.thickness
        );
        assert_eq!(recolored.collections[1], draft.collections[1]);
        assert_eq!(recolored.google_collections, draft.google_collections);
        assert_eq!(
            draft.collections[0].style,
            view.style_for(&view.profiles[0], &view.profiles[0].collections[0])
        );
        // Google row thickness: all 1..=16 accepted exactly, never clamped.
        for thickness in 1..=16u8 {
            let next = apply_calendar_edit(
                &draft,
                RingSelection::Google(1),
                &Edit::SetThickness(thickness),
            )
            .unwrap();
            assert_eq!(next.google_collections[1].style.thickness, thickness);
        }
        assert!(apply_calendar_edit(&draft, RingSelection::Google(0), &Edit::SetThickness(0)).is_none());
        assert!(apply_calendar_edit(&draft, RingSelection::Google(0), &Edit::SetThickness(17)).is_none());
        assert!(apply_calendar_edit(&draft, RingSelection::Yandex(0), &Edit::SetThickness(0)).is_none());
        assert!(apply_calendar_edit(&draft, RingSelection::Yandex(0), &Edit::SetThickness(17)).is_none());
        assert_eq!(
            apply_calendar_edit(&draft, RingSelection::Yandex(0), &Edit::SetThickness(16)).unwrap().collections[0].style.thickness,
            16
        );
        // Visibility is now a draft edit too (checkbox / old toggle button):
        // it changes ONLY visible, never the style or the subscription.
        for selection in [RingSelection::Yandex(0), RingSelection::Google(0)] {
            let visible = match selection {
                RingSelection::Yandex(i) => draft.collections[i].visible,
                RingSelection::Google(i) => draft.google_collections[i].visible,
                RingSelection::Local(_) => unreachable!(),
            };
            let toggled = apply_calendar_edit(&draft, selection, &Edit::ToggleVisible).unwrap();
            let new_visible = match selection {
                RingSelection::Yandex(i) => toggled.collections[i].visible,
                RingSelection::Google(i) => toggled.google_collections[i].visible,
                RingSelection::Local(_) => unreachable!(),
            };
            assert_eq!(new_visible, !visible);
            assert_eq!(toggled.appearance, draft.appearance);
            assert_eq!(toggled.collections[0].style, draft.collections[0].style);
            match selection {
                RingSelection::Yandex(_) => assert_eq!(toggled.google_collections, draft.google_collections),
                RingSelection::Google(_) => assert_eq!(toggled.collections, draft.collections),
                RingSelection::Local(_) => unreachable!(),
            }
        }
        // Shared gap / weekdays edits go through the same draft edit.
        let gap = apply_calendar_edit(&draft, RingSelection::Local(0), &Edit::SetGap(8)).unwrap();
        assert_eq!(gap.appearance.gap, 8);
        assert!(apply_calendar_edit(&draft, RingSelection::Local(0), &Edit::SetGap(9)).is_none());
        let days = apply_calendar_edit(
            &draft,
            RingSelection::Local(0),
            &Edit::SetWeekdays(WeekdaysPlacement::Outside),
        )
        .unwrap();
        assert_eq!(days.appearance.weekdays, WeekdaysPlacement::Outside);
        // Only colour, thickness and visibility apply to a calendar row.
        let inapplicable = [
            Edit::Remove,
            Edit::MoveUp,
            Edit::MoveDown,
            Edit::SetCountdown(Some(0)),
            Edit::Add(Schedule::deepseek()),
        ];
        for edit in &inapplicable {
            assert!(
                apply_calendar_edit(&draft, RingSelection::Yandex(0), edit).is_none(),
                "{edit:?} must not apply to a calendar row"
            );
        }
        assert!(apply_calendar_edit(
            &draft,
            RingSelection::Yandex(0),
            &Edit::SetColor("not-a-color".into())
        )
        .is_none());
    }

    #[test]
    fn local_only_controls_are_disabled_for_a_calendar_row() {
        let calendar_flags = local_controls_enabled(Some(RingSelection::Yandex(0)), 2);
        assert_eq!(calendar_flags, LocalControlsEnabled::default());
        assert_eq!(
            local_controls_enabled(Some(RingSelection::Google(0)), 2),
            LocalControlsEnabled::default()
        );
        let none = local_controls_enabled(None, 2);
        assert!(none.add, "Add stays available when nothing is selected");
        assert!(!none.replace && !none.delete && !none.toggle && !none.up && !none.down);
        assert_eq!(
            local_controls_enabled(Some(RingSelection::Local(2)), 2),
            LocalControlsEnabled::default()
        );
        let first = local_controls_enabled(Some(RingSelection::Local(0)), 2);
        assert!(first.add && first.replace && first.delete && first.toggle && !first.up && first.down);
        let last = local_controls_enabled(Some(RingSelection::Local(1)), 2);
        assert!(last.add && last.replace && last.delete && last.toggle && last.up && !last.down);
        let only = local_controls_enabled(Some(RingSelection::Local(0)), 1);
        assert!(!only.up && !only.down);
    }

    #[test]
    fn calendar_colour_helpers_roundtrip_the_same_rgb_bytes() {
        assert_eq!(colorref_from_rgb([0x11, 0x22, 0x33]), 0x0033_2211);
        assert_eq!(rgb_from_colorref(0x0033_2211), [0x11, 0x22, 0x33]);
        assert_eq!(rgb_from_hex("#112233"), Some([0x11, 0x22, 0x33]));
        assert_eq!(rgb_from_hex("#AbCdEf"), Some([0xab, 0xcd, 0xef]));
        assert_eq!(rgb_from_hex("red"), None);
        assert_eq!(rgb_from_hex("#12345"), None);
    }

    #[test]
    fn wait_for_calendar_receipt_returns_quit_when_wm_quit_arrives() {
        // WM_QUIT is thread-queue state: put one in this test thread's queue,
        // let the bounded wait consume + re-post it, and prove the outer modal
        // loop still receives the same quit (GetMessage returns 0 for it).
        unsafe {
            PostQuitMessage(17);
            let outcome = wait_for_calendar_receipt(null_mut(), u64::MAX);
            assert!(
                matches!(outcome, ReceiptWait::Quit),
                "WM_QUIT must end the wait at once, not spin to the timeout"
            );
            let mut message: MSG = zeroed();
            let got = GetMessageW(&mut message, null_mut(), 0, 0);
            assert_eq!(got, 0, "GetMessage returns 0 for WM_QUIT");
            assert_eq!(message.message, WM_QUIT);
            assert_eq!(message.wParam as i32, 17);
        }
    }

    #[test]
    fn calendar_apply_error_never_claims_local_changes_were_rolled_back_or_unsaved() {
        let error = "Ошибка записи";
        let after_local_save = calendar_apply_error(true, error);
        assert!(after_local_save.contains("Локальные расписания сохранены"), "{after_local_save}");
        assert!(after_local_save.contains("не применено"), "{after_local_save}");
        assert!(after_local_save.contains("не откатит"), "{after_local_save}");
        assert!(!after_local_save.contains("не изменены"), "{after_local_save}");
        let retry = calendar_apply_error(false, error);
        assert!(retry.contains("Оформление календарей не применено"), "{retry}");
        assert!(!retry.contains("не изменены"), "{retry}");
        assert!(retry.contains("Отмена"), "{retry}");
        assert!(retry.contains("не откатит"), "{retry}");
        assert!(retry.contains("сейчас или ранее"), "{retry}");
    }
}
