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

use w_clock::schedule::{
    Date, LocalOffset, Schedule, ScheduleList, SystemLocalOffset, MAX_SCHEDULE_BYTES,
};

use windows_sys::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, RECT,
    WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, GetMonitorInfoW, GetSysColorBrush, MonitorFromWindow, SetBkMode,
    COLOR_BTNFACE, HDC, HFONT, MONITOR_DEFAULTTONEAREST, MONITORINFO,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::{
    ChooseColorW, CommDlgExtendedError, GetOpenFileNameW, CHOOSECOLORW, CC_FULLOPEN, CC_RGBINIT,
    OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows_sys::Win32::UI::Controls::BST_CHECKED;
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, IsWindowEnabled, SetFocus, VK_ESCAPE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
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
    WM_KEYDOWN, WM_NCCREATE, WM_NCDESTROY, WM_SETFONT, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_EX_CONTROLPARENT, WS_EX_DLGMODALFRAME, WS_HSCROLL, WS_MAXIMIZEBOX,
    WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_THICKFRAME, WS_VISIBLE, WS_VSCROLL,
    WS_CLIPCHILDREN,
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

// ---- pure draft helpers (unit-tested without a window) --------------------

/// One edit of the local draft. The dialog always edits a clone and previews
/// it before the clone becomes the current draft.
#[derive(Debug, Clone, PartialEq, Eq)]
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
fn item_text(list: &ScheduleList, index: usize, warnings: &[String]) -> String {
    let Some(ring) = list.rings.get(index) else {
        return String::new();
    };
    let mut text = format!("{}. {}", index + 1, sanitize_line(&ring.schedule.name));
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

/// The thickness combobox has exactly the eight indexes 0..7 for 1..=8.
fn thickness_from_combo_index(index: usize) -> Option<u8> {
    if index < 8 {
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
            apply: null_mut(),
            cancel: null_mut(),
        }
    }

    fn all(&self) -> [HWND; 15] {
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
    selected: Option<usize>,
    dpi: u32,
    font: HFONT,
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
        | (LBS_NOINTEGRALHEIGHT as u32);
    let button_style = WS_TABSTOP | (BS_PUSHBUTTON as u32);
    let label_style = SS_LEFT | SS_NOPREFIX;

    (*d).controls.list = make("LISTBOX", "", list_style, ID_LIST)?;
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
    for thickness in 1..=8u8 {
        let text = thickness.to_string();
        let text_w = wide(&text);
        SendMessageW(combo, CB_ADDSTRING, 0, text_w.as_ptr() as LPARAM);
    }
    (*d).controls.thickness = combo;

    let check_style = WS_TABSTOP | (BS_AUTOCHECKBOX as u32);
    (*d).controls.countdown = make("BUTTON", "Отсчёт по выбранному", check_style, ID_COUNTDOWN)?;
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
    let count = (*d).draft.len();
    let mut texts = Vec::with_capacity(count);
    let mut widest = 0usize;
    for index in 0..count {
        let text = item_text(&(*d).draft, index, &(*d).warnings);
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
    let count = (*d).draft.len();
    let selected = (*d).selected.filter(|index| *index < count);
    (*d).selected = selected;
    let has_selection = selected.is_some();
    let visible = selected
        .and_then(|index| {
            let rings = &(*d).draft.rings;
            rings.get(index).map(|ring| ring.visible)
        })
        .unwrap_or(false);
    let enabled = |value: bool| -> i32 {
        if value {
            1
        } else {
            0
        }
    };

    EnableWindow(c.add, 1);
    EnableWindow(c.apply, 1);
    EnableWindow(c.cancel, 1);
    EnableWindow(c.replace, enabled(has_selection));
    EnableWindow(c.delete, enabled(has_selection));
    EnableWindow(c.color, enabled(has_selection));
    EnableWindow(c.toggle, enabled(has_selection));
    EnableWindow(c.thickness, enabled(has_selection));
    EnableWindow(c.up, enabled(selected.map(|i| i > 0).unwrap_or(false)));
    EnableWindow(
        c.down,
        enabled(selected.map(|i| i + 1 < count).unwrap_or(false)),
    );
    EnableWindow(c.countdown, enabled(has_selection && visible));

    let toggle_text = if has_selection && visible {
        "Скрыть"
    } else {
        "Показать"
    };
    let toggle_w = wide(toggle_text);
    SetWindowTextW(c.toggle, toggle_w.as_ptr());

    let index = match selected {
        Some(index) => {
            let thickness = (&(*d).draft.rings)[index].thickness;
            thickness as usize - 1
        }
        None => usize::MAX,
    };
    SendMessageW(c.thickness, CB_SETCURSEL, index, 0);

    let checked = selected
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
    let summary_height = scale_dip(20, dpi);
    let summary_y = row_a_y - gap - summary_height;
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
    let selected = (*dialog).selected;
    let Some(change) = apply_edit(&previous, selected, &edit) else {
        sync_controls(hwnd);
        return;
    };
    if change.list == previous {
        (*dialog).selected = change.selected;
        sync_controls(hwnd);
        return;
    }
    (*dialog).busy = true;
    let owner = (*dialog).owner;
    match super::preview_rings(owner, &change.list) {
        Ok(()) => {
            if (*dialog).done {
                (*dialog).busy = false;
                return;
            }
            let warnings = compute_warnings(&change.list);
            (*dialog).draft = change.list;
            (*dialog).warnings = warnings;
            (*dialog).selected = change.selected;
            (*dialog).busy = false;
            refresh_list(hwnd);
        }
        Err(error) => {
            // The failed candidate never became the draft. Preview the
            // unchanged previous draft again so the clock frame and preview
            // state agree with the rolled-back draft.
            let restored = super::preview_rings(owner, &previous);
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
    let Some(selected) = (*dialog)
        .selected
        .filter(|index| *index < (*dialog).draft.len())
    else {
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
    let Some(selected) = (*dialog)
        .selected
        .filter(|index| *index < (*dialog).draft.len())
    else {
        sync_controls(hwnd);
        return;
    };
    let initial = {
        let color = &(&(*dialog).draft.rings)[selected].color;
        colorref_from_hex(color).unwrap_or(0)
    };
    let Some(rgb) = choose_color(hwnd, dialog, initial) else {
        return;
    };
    if (*dialog).done || (*dialog).selected != Some(selected) {
        return;
    }
    let hex = hex_from_colorref(rgb);
    let same_color = {
        let color = &(&(*dialog).draft.rings)[selected].color;
        color.eq_ignore_ascii_case(&hex)
    };
    if same_color {
        return;
    }
    preview_edit(hwnd, Edit::SetColor(hex));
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
    preview_edit(hwnd, Edit::SetThickness(thickness));
}

unsafe fn on_countdown(hwnd: HWND) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    let checked = SendMessageW((*dialog).controls.countdown, BM_GETCHECK, 0, 0)
        == BST_CHECKED as LRESULT;
    let Some(selected) = (*dialog)
        .selected
        .filter(|index| *index < (*dialog).draft.len())
    else {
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

/// Apply validates, saves and only then closes the dialog. Any error keeps the
/// dialog open with the draft intact; the saved set is not claimed as changed.
unsafe fn apply_draft(hwnd: HWND) {
    let dialog = dialog_ptr(hwnd);
    if dialog.is_null() || (*dialog).busy || (*dialog).done {
        return;
    }
    (*dialog).busy = true;
    let draft = (*dialog).draft.clone();
    let owner = (*dialog).owner;
    match super::commit_rings(owner, &draft) {
        Ok(()) => {
            (*dialog).busy = false;
            close_dialog(hwnd);
        }
        Err(error) => {
            (*dialog).busy = false;
            show_error(
                hwnd,
                &format!(
                    "Не удалось применить изменения:\n\n{error}\n\nСохранённый набор не изменён; черновик остался открытым."
                ),
            );
            sync_controls(hwnd);
        }
    }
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
                preview_edit(hwnd, Edit::ToggleVisible);
            }
        }
        ID_UP => {
            if notification == BN_CLICKED {
                preview_edit(hwnd, Edit::MoveUp);
            }
        }
        ID_DOWN => {
            if notification == BN_CLICKED {
                preview_edit(hwnd, Edit::MoveDown);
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
//   INPUTS: { owner: HWND - clock window that owns and is disabled by the dialog; initial: ScheduleList - editable draft; warnings: Vec<String> - per-index calendar warnings, empty string when clean }
//   OUTPUTS: { Result<(), String> - Ok for Apply success, Cancel, Esc or the close box; Err only when the dialog cannot be created or the message loop fails }
//   SIDE_EFFECTS: calls super::preview_rings(owner, draft) after each edit and super::commit_rings(owner, draft) on Apply; disables the owner while open; never saves on Cancel.
// END_CONTRACT: show
pub(super) fn show(
    owner: HWND,
    initial: ScheduleList,
    warnings: Vec<String>,
) -> Result<(), String> {
    // START_BLOCK_DIALOG_SETUP
    if let Err(error) = initial.validate() {
        return Err(format!("Некорректный черновик списка расписаний: {error}"));
    }
    let warnings = normalize_warnings(warnings, initial.len());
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
        selected: None,
        dpi,
        font: null_mut(),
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
        assert!(apply_edit(&list, Some(0), &Edit::SetThickness(9)).is_none());
        assert_eq!(thickness_from_combo_index(0), Some(1));
        assert_eq!(thickness_from_combo_index(7), Some(8));
        assert_eq!(thickness_from_combo_index(8), None);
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
        let error = show(null_mut(), list, vec![String::new()]).unwrap_err();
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
                selected: None,
                dpi: 96,
                font,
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
}
