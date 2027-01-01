//! M-WINDOW calendar account dialog (T-008): a single non-modal Russian
//! Windows window that manages Yandex accounts through the existing
//! CalendarWindow/CalendarCoordinator/CalendarView API.
//!
//! The dialog never opens the vault, never touches a credential store and
//! never starts a network request on the UI thread: it only reads the
//! immutable CalendarView and puts commands into the coordinator's bounded
//! mailbox. A refused mailbox is shown, not retried behind the user's back.
//! The password field is a native ES_PASSWORD edit; its text is read only at
//! the moment of a login command and is cleared right after that command was
//! accepted. No Rust value and no Debug output contains it.
//!
//! The window is modeless: the owner is never disabled and no nested message
//! loop is created. The main message loop feeds keyboard navigation here via
//! is_dialog_message(), and on_calendar_view_message() forwards the newest
//! view notification with a pointer-free PostMessage.
//!
//! T-009: the appearance block edits shared gap/weekdays (also without any
//! account), per-calendar visibility (separate from the subscription), colour
//! and thickness 1..=16 in a dialog draft. "Предпросмотр" asks main to render
//! that draft over the fresh view; "Сохранить оформление" queues ONE atomic
//! coordinator command and claims success only from the written view. Cancel,
//! X and Esc drop only the draft/preview; they send no rollback command.
//! T-010 seam: the tooltip reads main's single PublishedView projection/index;
//! this dialog has no part in it.
//!
//! T-007: one manager, TWO permanent provider pages (CalendarPage: Яндекс /
//! Google). The permanent tab row switches the page without sending a command:
//! each page keeps its own account/calendar selection, its own notice, its own
//! empty state and its own sign-in form; an own Google login watch survives the
//! switch and still cancels. Both pages edit the one shared appearance draft.
//! The Google page never has a password field: google_login/google_reauth use
//! the coordinator's GoogleLoginHandle attempt + window generation, the 250 ms
//! timer, and the synchronous cancel on the button / dialog close. Google
//! accounts are selected by stable key and commands use fresh sessions/targets.
//! The Google page has the explicit «Выбрать JSON клиента…» button: it is the
//! only file-picker entry (OFN_NOCHANGEDIR, liveness checked after the modal
//! dialog). It saves only the validated absolute path, never the JSON; a path
//! chosen before the lazy load works without restart, a replacement after a
//! loaded client asks for a restart. Page-only click ids are guarded so the
//! default Enter (Yandex connect) cannot fire on the Google page.
//! T-007 header feedback: the EXISTING google_setup_hint next to the buttons
//! shows short own login progress/result and JSON setup/restart results; a
//! generic notice of another action is never mixed into it.

// START_MODULE_CONTRACT
//   PURPOSE: Non-modal account manager for Yandex (domain login with a masked application-password field) and Google (system-browser OAuth through the coordinator's GoogleLoginHandle): account list/selection, subscriptions, pause, interval, manual refresh/retry, ages and errors, confirmed disconnect only after the record, pending deletion retry, storage/queue/zone/startup messages, google_login_view status/timer and own-attempt cancellation.
//   SCOPE: A modeless native dialog over the existing CalendarCoordinator view, GoogleLoginView and commands. Appearance draft: shared gap/weekdays, per-calendar visibility/colour/thickness (1..=16) for both providers, preview via main, atomic save confirmation by view. No vault/network of its own, no Google password field, no tooltips (T-010), no schedule storage.
//   DEPENDS: M-CALENDAR-SYNC (CalendarView, CalendarCoordinator, GoogleLoginView), M-WINDOW (window loop, source lookup)
//   LINKS: M-WINDOW, V-M-WINDOW, M-CALENDAR-SYNC, V-M-CALENDAR-SYNC
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   DialogState / CalendarPage - pure UI state: active page, per-page selected account key and collection, per-page notice, armed disconnect confirmation and pending disconnect; observe() reacts only to factual views (no login receipt from clocks or collection errors).
//   CalendarCommands - the small command set the dialog needs; implemented for CalendarCoordinator.
//   validate_credentials / parse_interval - login and interval validation with safe Russian text.
//   describe_calendar_error / describe_storage_failure / rejection_text - safe user-facing explanations, never raw payloads.
//   format_age / relative_deadline / format_utc_time - deterministic age and retry formatting from view.sampled_at.
//   collection_row / account_row / account_details - complete list rows and the selected-account summary.
//   zone_text / provider_storage_alert - zone state and the active page's storage/unfinished-write messages.
//   page_empty_text / page_form_height / layout_accounts_top - page-scoped empty-state copy and pure DPI layout (including the explicit Google JSON setup hint/button).
//   command_allowed_on_page / choose_google_client_json - the page-only click guard (including default Enter) and the ONE modal file picker, with dialog-generation liveness check after it.
//   google_setup_saved_notice - success wording for the JSON setup (plain first-login vs explicit restart request for the already loaded client cache).
//   google_setup_hint_text / google_login_hint_error / google_setup_saved_hint - dynamic SHORT top hint next to the Google buttons: own login progress, early/terminal result (exact missing-config sentence), cancel/retry, setup saved/restart; never generic page notices.
//   open_page / open_and_start_google_login / close / notify_view_changed / is_dialog_message - the one modeless window lifecycle and its integration points.
//   dialog_wnd_proc / refresh_view / layout_dialog - Win32 shell: controls, adaptive DPI layout with its own vertical scroll, startup poll timer, commands and view-driven repaint without losing input or list scroll.
//   GoogleDialogState / GoogleLoginStart - separate Google selection/confirm state and one own sign-in attempt + window generation, with synchronous cancel from the coordinator handle.
//   google_account_row / google_collection_row / google_account_details / google_login_progress_text - safe Russian Google presentation (numbered, primary-calendar name, no raw sub/token/control characters).
//   google_login_start / google_reauth_start / google_cancel_login_click / observe_google_login / google_login_closed - T-007 sign-in lifecycle, receipt and close-time cancel; timer decision helper.
//   open_and_start_google_login - «Календари → Подключить Google…» entry switches an open window to the GOOGLE page and starts its browser sign-in.
// END_MODULE_MAP

use std::cell::Cell;
use std::fmt;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStringExt;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use url::Url;

use w_clock_calendar::{CalendarError, Credentials, TransportError};

use crate::calendar_sync::appearance::{
    next_appearance_request, AppearanceCollectionDraft, AppearanceUpdate, CalendarAppearanceDraft,
    GoogleAppearanceDraft, WeekdaysPlacement, MAX_CALENDAR_THICKNESS, MAX_RING_GAP,
    MIN_CALENDAR_THICKNESS,
};
use crate::calendar_sync::coordinator::{
    CalendarCoordinator, CalendarView, CollectionStatus, CollectionView, CommandRejected,
    GoogleAccountError, GoogleAccountView, GoogleCalendarView, GoogleLoginHandle, GoogleLoginView,
    GoogleLoginStartError, ProfileView, StorageFailure,
};
use crate::calendar_sync::google_store::GoogleAuthState;
use crate::calendar_sync::identity::{
    CalendarCollectionTarget, CalendarSession, GoogleAccountKey, GoogleCalendarId,
};
use crate::calendar_sync::{ProfileKey, MAX_INTERVAL_MINUTES, MIN_INTERVAL_MINUTES};
use crate::google::{GoogleCalendarError, GoogleLoginError};

// ---- safe, deterministic presentation (pure; unit-tested without a window) --

/// How serious a local dialog notice is (colour/label only; text is separate).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeLevel {
    Info,
    Success,
    Warning,
    Error,
}

/// One user-facing message of the dialog. Debug deliberately prints no text:
/// messages can contain an account address (never a password).
#[derive(Clone, PartialEq, Eq)]
pub struct Notice {
    pub level: NoticeLevel,
    pub text: String,
}

impl Notice {
    pub fn info(text: impl Into<String>) -> Self {
        Self { level: NoticeLevel::Info, text: text.into() }
    }
    pub fn success(text: impl Into<String>) -> Self {
        Self { level: NoticeLevel::Success, text: text.into() }
    }
    pub fn warning(text: impl Into<String>) -> Self {
        Self { level: NoticeLevel::Warning, text: text.into() }
    }
    pub fn error(text: impl Into<String>) -> Self {
        Self { level: NoticeLevel::Error, text: text.into() }
    }
}

impl fmt::Debug for Notice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Notice")
            .field("level", &self.level)
            .field("text", &"<redacted in Debug>")
            .finish()
    }
}

/// One Google sign-in attempt the dialog started. The attempt id is the
/// coordinator's unique id; cancel is the synchronous `GoogleLoginHandle::cancel`
/// (false means the attempt is already writing and cannot be cancelled any more).
pub struct GoogleLoginStart {
    attempt: u64,
    cancel: Box<dyn Fn() -> bool>,
}

impl GoogleLoginStart {
    /// Build a handle for deterministic tests or a seam implementation.
    pub fn new(attempt: u64, cancel: impl Fn() -> bool + 'static) -> Self {
        Self {
            attempt,
            cancel: Box::new(cancel),
        }
    }

    fn from_handle(handle: GoogleLoginHandle) -> Self {
        let attempt = handle.attempt();
        Self::new(attempt, move || {
            handle.cancel();
            handle.is_cancelled()
        })
    }

    /// The unique attempt this handle belongs to.
    pub fn attempt(&self) -> u64 {
        self.attempt
    }

    /// Cancel only this attempt. True only when it had not started writing.
    pub fn cancel(&self) -> bool {
        (self.cancel)()
    }
}

impl fmt::Debug for GoogleLoginStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleLoginStart")
            .field("attempt", &self.attempt)
            .finish()
    }
}

/// The minimal command surface of CalendarCoordinator used by the dialog.
/// Tests use a recording fake; the real implementation forwards unchanged.
pub trait CalendarCommands {
    fn login(&self, credentials: Credentials) -> Result<(), CommandRejected>;
    fn disconnect(&self, key: ProfileKey) -> Result<(), CommandRejected>;
    fn retry_disconnect(&self, key: ProfileKey) -> Result<(), CommandRejected>;
    fn set_paused(&self, profile: w_clock_calendar::ProfileId, paused: bool)
        -> Result<(), CommandRejected>;
    fn set_interval_minutes(
        &self,
        profile: w_clock_calendar::ProfileId,
        minutes: u32,
    ) -> Result<(), CommandRejected>;
    fn set_selected(
        &self,
        profile: w_clock_calendar::ProfileId,
        href: Url,
        selected: bool,
    ) -> Result<(), CommandRejected>;
    fn set_appearance(&self, update: AppearanceUpdate) -> Result<(), CommandRejected>;
    fn refresh_now(&self, profile: w_clock_calendar::ProfileId) -> Result<(), CommandRejected>;
    fn retry_now(&self, profile: w_clock_calendar::ProfileId) -> Result<(), CommandRejected>;

    // ---- Google: a separate provider-typed command surface ----------------
    fn google_login_start(&self) -> Result<GoogleLoginStart, GoogleLoginStartError>;
    fn google_reauth_start(
        &self,
        session: CalendarSession,
    ) -> Result<GoogleLoginStart, GoogleLoginStartError>;
    fn google_login_view(&self) -> GoogleLoginView;
    fn google_disconnect(&self, session: CalendarSession) -> Result<(), CommandRejected>;
    fn google_retry_disconnect(&self, session: CalendarSession) -> Result<(), CommandRejected>;
    fn google_set_paused(
        &self,
        session: CalendarSession,
        paused: bool,
    ) -> Result<(), CommandRejected>;
    fn google_set_interval_minutes(
        &self,
        session: CalendarSession,
        minutes: u32,
    ) -> Result<(), CommandRejected>;
    fn google_set_selected(
        &self,
        target: CalendarCollectionTarget,
        selected: bool,
    ) -> Result<(), CommandRejected>;
    fn google_refresh_now(&self, session: CalendarSession) -> Result<(), CommandRejected>;
    fn google_retry_now(&self, session: CalendarSession) -> Result<(), CommandRejected>;
}

impl CalendarCommands for CalendarCoordinator {
    fn login(&self, credentials: Credentials) -> Result<(), CommandRejected> {
        CalendarCoordinator::login(self, credentials)
    }
    fn disconnect(&self, key: ProfileKey) -> Result<(), CommandRejected> {
        CalendarCoordinator::disconnect(self, key)
    }
    fn retry_disconnect(&self, key: ProfileKey) -> Result<(), CommandRejected> {
        CalendarCoordinator::retry_disconnect(self, key)
    }
    fn set_paused(
        &self,
        profile: w_clock_calendar::ProfileId,
        paused: bool,
    ) -> Result<(), CommandRejected> {
        CalendarCoordinator::set_paused(self, profile, paused)
    }
    fn set_interval_minutes(
        &self,
        profile: w_clock_calendar::ProfileId,
        minutes: u32,
    ) -> Result<(), CommandRejected> {
        CalendarCoordinator::set_interval_minutes(self, profile, minutes)
    }
    fn set_selected(
        &self,
        profile: w_clock_calendar::ProfileId,
        href: Url,
        selected: bool,
    ) -> Result<(), CommandRejected> {
        CalendarCoordinator::set_selected(self, profile, href, selected)
    }
    fn set_appearance(&self, update: AppearanceUpdate) -> Result<(), CommandRejected> {
        CalendarCoordinator::set_appearance(self, update)
    }
    fn refresh_now(&self, profile: w_clock_calendar::ProfileId) -> Result<(), CommandRejected> {
        CalendarCoordinator::refresh_now(self, profile)
    }
    fn retry_now(&self, profile: w_clock_calendar::ProfileId) -> Result<(), CommandRejected> {
        CalendarCoordinator::retry_now(self, profile)
    }

    fn google_login_start(&self) -> Result<GoogleLoginStart, GoogleLoginStartError> {
        CalendarCoordinator::google_login(self).map(GoogleLoginStart::from_handle)
    }

    fn google_reauth_start(
        &self,
        session: CalendarSession,
    ) -> Result<GoogleLoginStart, GoogleLoginStartError> {
        CalendarCoordinator::google_reauth(self, session).map(GoogleLoginStart::from_handle)
    }

    fn google_login_view(&self) -> GoogleLoginView {
        CalendarCoordinator::google_login_view(self)
    }

    fn google_disconnect(&self, session: CalendarSession) -> Result<(), CommandRejected> {
        CalendarCoordinator::google_disconnect(self, session)
    }

    fn google_retry_disconnect(&self, session: CalendarSession) -> Result<(), CommandRejected> {
        CalendarCoordinator::google_retry_disconnect(self, session)
    }

    fn google_set_paused(
        &self,
        session: CalendarSession,
        paused: bool,
    ) -> Result<(), CommandRejected> {
        CalendarCoordinator::google_set_paused(self, session, paused)
    }

    fn google_set_interval_minutes(
        &self,
        session: CalendarSession,
        minutes: u32,
    ) -> Result<(), CommandRejected> {
        CalendarCoordinator::google_set_interval_minutes(self, session, minutes)
    }

    fn google_set_selected(
        &self,
        target: CalendarCollectionTarget,
        selected: bool,
    ) -> Result<(), CommandRejected> {
        CalendarCoordinator::google_set_selected(self, target, selected)
    }

    fn google_refresh_now(&self, session: CalendarSession) -> Result<(), CommandRejected> {
        CalendarCoordinator::google_refresh_now(self, session)
    }

    fn google_retry_now(&self, session: CalendarSession) -> Result<(), CommandRejected> {
        CalendarCoordinator::google_retry_now(self, session)
    }
}

/// Full-address login rule, identical to Credentials::new: exactly one @,
/// non-empty local and domain parts, no whitespace/control/colon in either.
/// Accepts personal and custom-domain addresses (no yandex.ru-only check).
pub fn is_full_login(login: &str) -> bool {
    let mut parts = login.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && local
            .chars()
            .chain(domain.chars())
            .all(|c| !c.is_whitespace() && !c.is_control() && c != ':')
}

/// Validate the two fields and build Credentials. Returns safe Russian text;
/// the password is never echoed into an error.
pub fn validate_credentials(login: &str, password: &str) -> Result<Credentials, String> {
    let login = login.trim();
    if login.is_empty() {
        return Err(
            "Введите полный адрес Яндекс-аккаунта: имя@yandex.ru или имя@ваш-домен.".to_owned(),
        );
    }
    if !is_full_login(login) {
        return Err(
            "Нужен полный адрес с доменом: имя@yandex.ru или имя@company.ru (без пробелов)."
                .to_owned(),
        );
    }
    if password.is_empty() {
        return Err(
            "Введите пароль приложения «Календарь» из Яндекс ID (не основной пароль Яндекса)."
                .to_owned(),
        );
    }
    Credentials::new(login, password).map_err(|_| {
        "Нужен полный адрес и пароль приложения «Календарь» из Яндекс ID.".to_owned()
    })
}

/// Parse the per-account interval text. Accepted range mirrors the vault.
pub fn parse_interval(text: &str) -> Result<u32, String> {
    let trimmed = text.trim();
    let value: u32 = trimmed.parse().map_err(|_| {
        format!(
            "Интервал — целое число минут от {MIN_INTERVAL_MINUTES} до {MAX_INTERVAL_MINUTES}."
        )
    })?;
    if !(MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(&value) {
        return Err(format!(
            "Интервал должен быть от {MIN_INTERVAL_MINUTES} до {MAX_INTERVAL_MINUTES} минут."
        ));
    }
    Ok(value)
}

/// Safe Russian explanation of a typed calendar error. No URL, login, event
/// title or raw server text is ever included (static labels only).
pub fn describe_calendar_error(error: &CalendarError) -> String {
    match error {
        CalendarError::InvalidCredentials => {
            "нужны полный адрес и пароль приложения «Календарь»".to_owned()
        }
        CalendarError::InvalidLimits => "недопустимые ограничения запроса".to_owned(),
        CalendarError::InvalidUrl(_) => "адрес календаря отклонён проверкой безопасности".to_owned(),
        CalendarError::Transport(error) => match error {
            TransportError::Timeout => "Яндекс не ответил вовремя".to_owned(),
            TransportError::Network => "нет связи с Яндексом".to_owned(),
            TransportError::Tls => "не удалось проверить защищённое соединение".to_owned(),
            TransportError::Protocol => "соединение с Яндексом оборвалось".to_owned(),
            TransportError::ResponseTooLarge { .. } => "ответ Яндекса слишком большой".to_owned(),
            TransportError::InvalidUrl(_) => {
                "адрес запроса отклонён проверкой безопасности".to_owned()
            }
            TransportError::InvalidRequest => "не удалось сформировать запрос".to_owned(),
            TransportError::Other => "сбой связи с Яндексом".to_owned(),
        },
        CalendarError::RedirectBlocked { status } => {
            format!("Яндекс перенаправил запрос (HTTP {status}) — переходы запрещены")
        }
        CalendarError::Unauthorized => "нужен повторный вход (HTTP 401)".to_owned(),
        CalendarError::Forbidden => "доступ запрещён (HTTP 403)".to_owned(),
        CalendarError::NotFound => "календарь не найден (HTTP 404)".to_owned(),
        CalendarError::RateLimited { status, .. } => {
            format!("Яндекс ограничил частоту запросов (HTTP {status})")
        }
        CalendarError::UnexpectedStatus { status } => {
            format!("неожиданный ответ Яндекса (HTTP {status})")
        }
        CalendarError::XmlMalformed => "Яндекс прислал некорректный XML".to_owned(),
        CalendarError::XmlDtdForbidden => "Яндекс прислал недопустимый XML".to_owned(),
        CalendarError::XmlTooComplex => "ответ Яндекса слишком сложный".to_owned(),
        CalendarError::NotMultistatus => "неожиданный формат ответа Яндекс Календаря".to_owned(),
        CalendarError::MissingPrincipal => "Яндекс не сообщил владельца календаря".to_owned(),
        CalendarError::MissingCalendarHomeSet => "Яндекс не сообщил адрес календарей".to_owned(),
        CalendarError::InvalidDavResponse(_) => {
            "неожиданный ответ Яндекс Календаря".to_owned()
        }
        CalendarError::IncompleteResponse(_) => {
            "Яндекс вернул неполный список событий — календарь не обновлён".to_owned()
        }
        CalendarError::InvalidCalendar(_) => {
            "Яндекс вернул события в недопустимом формате".to_owned()
        }
        CalendarError::InvalidWeek => "не удалось определить границы недели".to_owned(),
    }
}

/// The two storage failure categories of the view, never a raw disk error.
pub fn describe_storage_failure(failure: StorageFailure) -> &'static str {
    match failure {
        StorageFailure::Begin => {
            "не удалось записать отметку о начале запроса — запрос не отправлен"
        }
        StorageFailure::Save => {
            "не удалось сохранить результат обновления — новый успех не подтверждён, показаны прежние данные"
        }
    }
}

/// A command that the bounded coordinator mailbox did not accept.
pub fn rejection_text(rejected: CommandRejected) -> &'static str {
    match rejected {
        CommandRejected::Full => {
            "Очередь команд календарей переполнена — действие не отправлено. Повторите его чуть позже."
        }
        CommandRejected::Stopped => "Календари остановлены — действие не отправлено.",
    }
}

/// Age in words. Rounded down (a minute has not passed yet while it is 59 s).
pub fn format_age(age: Duration) -> String {
    let secs = age.as_secs();
    if secs < 60 {
        return "меньше минуты".to_owned();
    }
    if secs < 3600 {
        return format!("{} мин", secs / 60);
    }
    if secs < 86_400 {
        let hours = secs / 3600;
        let minutes = (secs % 3600) / 60;
        if minutes == 0 {
            return format!("{hours} ч");
        }
        return format!("{hours} ч {minutes} мин");
    }
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    if hours == 0 {
        format!("{days} дн")
    } else {
        format!("{days} дн {hours} ч")
    }
}

/// "через 5 мин" relative to the view's sampled_at, rounded up so a retry is
/// never advertised earlier than its deadline.
pub fn relative_deadline(deadline: SystemTime, sampled_at: SystemTime) -> String {
    match deadline.duration_since(sampled_at) {
        Err(_) => "уже сейчас".to_owned(),
        Ok(wait) => {
            let secs = wait.as_secs();
            if secs == 0 {
                return "уже сейчас".to_owned();
            }
            let minutes = (secs + 59) / 60;
            if minutes < 60 {
                format!("через {minutes} мин")
            } else {
                let hours = minutes / 60;
                let rest = minutes % 60;
                if rest == 0 {
                    format!("через {hours} ч")
                } else {
                    format!("через {hours} ч {rest} мин")
                }
            }
        }
    }
}

/// UTC timestamp for a view time; the only absolute time source in the dialog.
pub fn format_utc_time(at: SystemTime) -> String {
    let value: DateTime<Utc> = at.into();
    value.format("%d.%m.%Y %H:%M UTC").to_string()
}

/// Print a collection title from the server on one line and within a bound.
/// Control characters (including newlines and NUL) are flattened, runs of
/// whitespace collapse, and an absent/empty title becomes "(без названия)".
pub fn clean_collection_name(name: Option<&str>) -> String {
    let Some(name) = name else {
        return "(без названия)".to_owned();
    };
    let flat: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flattened = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if flattened.is_empty() {
        return "(без названия)".to_owned();
    }
    const LIMIT: usize = 80;
    if flattened.chars().count() <= LIMIT {
        return flattened;
    }
    let mut cut: String = flattened.chars().take(LIMIT).collect();
    cut.push('…');
    cut
}

pub fn collection_status_text(status: CollectionStatus) -> &'static str {
    match status {
        CollectionStatus::NotSelected => "не подключён",
        CollectionStatus::Waiting => "ожидает загрузки",
        CollectionStatus::InFlight => "загрузка идёт",
        CollectionStatus::Ready => "готов",
        CollectionStatus::Failed => "ошибка обновления",
        CollectionStatus::Forbidden => "доступ запрещён (403)",
        CollectionStatus::Unauthorized => "нужен повторный вход (401)",
        CollectionStatus::Paused => "пауза",
    }
}

/// Safely cleaned display name of the account's primary calendar, if any.
/// Only the Google display name is used: the opaque sub/calendar id never
/// enters user-facing text, and control characters are flattened and bounded.
fn google_primary_calendar_name(account: &GoogleAccountView) -> Option<String> {
    let primary = account
        .calendars
        .iter()
        .find(|calendar| calendar.primary)
        .or_else(|| {
            account
                .calendars
                .iter()
                .find(|calendar| calendar.calendar_id.as_str() == "primary")
        })?;
    let cleaned = clean_collection_name(primary.display_name.as_deref());
    if cleaned == "(без названия)" {
        None
    } else {
        Some(cleaned)
    }
}

/// Number plus the optional cleaned primary-calendar name, for example
/// "Google-аккаунт №2 «Работа»". Used by rows, details and confirmations.
pub fn google_account_numbered_label(index: usize, account: &GoogleAccountView) -> String {
    match google_primary_calendar_name(account) {
        Some(name) => format!("Google-аккаунт №{} «{}»", index + 1, name),
        None => format!("Google-аккаунт №{}", index + 1),
    }
}

/// A display label for one Google account: the opaque verified `sub` is
/// never shown. Accounts are numbered in the immutable view order; actions
/// still address the stable key, never the index.
#[allow(dead_code)]
pub fn google_account_label(view: &CalendarView, account: &GoogleAccountKey) -> String {
    match view.google_accounts.iter().position(|candidate| &candidate.account == account) {
        Some(index) => google_account_numbered_label(index, &view.google_accounts[index]),
        None => "Google-аккаунт".to_owned(),
    }
}

fn google_http_error_text(error: &crate::google::GoogleHttpError) -> String {
    use crate::google::GoogleHttpError as E;
    match error {
        E::InvalidRequest => "запрос к Google составлен неверно".to_owned(),
        E::InvalidUrl => "адрес запроса Google отклонён проверкой безопасности".to_owned(),
        E::Timeout => "Google не ответил вовремя".to_owned(),
        E::Network => "нет связи с Google".to_owned(),
        E::Tls => "не удалось проверить защищённое соединение с Google".to_owned(),
        E::Protocol => "соединение с Google нарушило протокол".to_owned(),
        E::ResponseTooLarge { .. } => "ответ Google слишком большой".to_owned(),
        E::Other => "сбой связи с Google".to_owned(),
    }
}

/// Safe Russian explanation of a Google Calendar error. Nothing here echoes a
/// calendar id, event, URL, token or server body. ConfigurationUnavailable is
/// explicitly NOT a revocation: only AccessLost / confirmed auth loss is.
pub fn describe_google_calendar_error(error: &GoogleCalendarError) -> String {
    match error {
        GoogleCalendarError::Transport(error) => google_http_error_text(error),
        GoogleCalendarError::Unauthorized => {
            "Google отклонил токен (401) — нужен повторный вход".to_owned()
        }
        GoogleCalendarError::ClientBinding => {
            "сохранённый доступ Google относится к другому OAuth-клиенту — нужен повторный вход"
                .to_owned()
        }
        GoogleCalendarError::ConfigurationUnavailable => {
            "настройки Google OAuth недоступны: нажмите «Выбрать JSON клиента…» на странице Google и выберите JSON OAuth-клиента Desktop — это не отзыв доступа; данные не потеряны".to_owned()
        }
        GoogleCalendarError::QuotaExceeded { .. } => {
            "превышена квота Google Calendar — обновление отложено".to_owned()
        }
        GoogleCalendarError::AccessLost => {
            "доступ к календарю Google отозван (403) — календарь скрыт".to_owned()
        }
        GoogleCalendarError::Forbidden => "Google запретил доступ к календарю (403)".to_owned(),
        GoogleCalendarError::NotFound => "календарь не найден в Google (404)".to_owned(),
        GoogleCalendarError::RateLimited { .. } => {
            "Google ограничил частоту запросов (429)".to_owned()
        }
        GoogleCalendarError::Server { status, .. } => {
            format!("временная ошибка Google (HTTP {status})")
        }
        GoogleCalendarError::UnexpectedStatus(status) => {
            format!("Google вернул неожиданный ответ (HTTP {status})")
        }
        GoogleCalendarError::MalformedResponse => {
            "Google вернул данные в недопустимом формате".to_owned()
        }
        GoogleCalendarError::ResponseTooLarge { limit } => {
            format!("ответ Google слишком большой (предел {limit} байт)")
        }
        GoogleCalendarError::TooManyPages { limit } => {
            format!("Google вернул слишком много страниц (предел {limit})")
        }
        GoogleCalendarError::TooManyItems { limit } => {
            format!("Google вернул слишком много событий (предел {limit})")
        }
        GoogleCalendarError::PaginationCycle => {
            "Google повторил страницу списка — загрузка остановлена".to_owned()
        }
        GoogleCalendarError::DuplicateCalendarId => {
            "Google вернул один календарь дважды — список не принят".to_owned()
        }
        GoogleCalendarError::InvalidRequest => {
            "не удалось сформировать запрос к Google".to_owned()
        }
        GoogleCalendarError::InvalidCalendarId => {
            "идентификатор календаря Google отклонён проверкой безопасности".to_owned()
        }
    }
}

/// Account-level Google problem in plain Russian.
pub fn describe_google_account_error(error: &GoogleAccountError) -> String {
    match error {
        GoogleAccountError::Calendar(error) => describe_google_calendar_error(error),
        GoogleAccountError::RefreshTemporary => {
            "временный отказ обновления доступа Google — прежний доступ сохранён, повторим позже"
                .to_owned()
        }
        GoogleAccountError::ReauthRequired => "нужен повторный вход Google".to_owned(),
        GoogleAccountError::RefreshResultLost => {
            "результат обновления доступа Google потерян — нужен повторный вход".to_owned()
        }
    }
}

/// Safe Russian text for every interactive-login failure. Configuration is
/// named as configuration, never as a revoked account.
pub fn describe_google_login_error(error: &GoogleLoginError) -> String {
    match error {
        GoogleLoginError::Cancelled => "вход Google отменён".to_owned(),
        GoogleLoginError::TimedOut => "время ожидания входа Google истекло".to_owned(),
        GoogleLoginError::StateMismatch => {
            "ответ Google не прошёл проверку state — повторите вход".to_owned()
        }
        GoogleLoginError::AccessDenied => "доступ в Google не предоставлен".to_owned(),
        GoogleLoginError::InvalidCallback(_) => {
            "Google вернул некорректный ответ входа — повторите".to_owned()
        }
        GoogleLoginError::LoopbackUnavailable => {
            "не удалось открыть локальный адрес для ответа Google".to_owned()
        }
        GoogleLoginError::Browser(_) => "не удалось открыть системный браузер".to_owned(),
        GoogleLoginError::RandomSourceUnavailable => {
            "системный источник случайных чисел недоступен".to_owned()
        }
        GoogleLoginError::Transport(error) => google_http_error_text(error),
        GoogleLoginError::TokenEndpointStatus(status) => {
            format!("Google отклонил обмен кода (HTTP {status})")
        }
        GoogleLoginError::TokenEndpointRetry { status, .. } => format!(
            "Google временно недоступен при обмене кода (HTTP {status}) — повторите позже"
        ),
        GoogleLoginError::UserInfoEndpointStatus(status) => {
            format!("Google не подтвердил аккаунт (HTTP {status})")
        }
        GoogleLoginError::InvalidTokenResponse => {
            "Google вернул некорректный ответ с токеном".to_owned()
        }
        GoogleLoginError::InvalidUserInfoResponse => {
            "Google вернул некорректные данные аккаунта".to_owned()
        }
        GoogleLoginError::ScopeMismatch => {
            "Google не выдал доступ только на чтение календарей".to_owned()
        }
        GoogleLoginError::MissingRefreshToken => {
            "Google не выдал постоянный доступ — войдите снова".to_owned()
        }
        GoogleLoginError::AccountMismatch => {
            "в браузере выбран другой Google-аккаунт — нужен тот же".to_owned()
        }
        GoogleLoginError::PreviousTokenRejected => {
            "сохранённый доступ относится к другому клиенту или аккаунту".to_owned()
        }
        GoogleLoginError::InvalidGrant => {
            "доступ Google отозван или истёк — войдите снова".to_owned()
        }
        GoogleLoginError::ClientRejected => "Google отклонил OAuth-клиент".to_owned(),
        GoogleLoginError::Configuration(error) => error.to_string(),
        GoogleLoginError::Storage => {
            "не удалось сохранить доступ Google — вход не подтверждён".to_owned()
        }
    }
}

/// Why a Google sign-in could not be started synchronously.
pub fn google_login_start_error_text(error: GoogleLoginStartError) -> String {
    match error {
        GoogleLoginStartError::Busy => {
            "Вход Google уже выполняется — дождитесь завершения или нажмите «Отменить вход»."
                .to_owned()
        }
        GoogleLoginStartError::StaleSession => {
            "Сеанс Google устарел — обновите список и выберите аккаунт снова.".to_owned()
        }
        GoogleLoginStartError::Full => rejection_text(CommandRejected::Full).to_owned(),
        GoogleLoginStartError::Stopped => rejection_text(CommandRejected::Stopped).to_owned(),
    }
}

/// Intermediate text for the dialog's OWN active sign-in only. A terminal
/// outcome is never rendered from the global google_login_view: it is a
/// one-shot receipt through observe_google_login for our exact attempt and
/// window generation. A foreign attempt's in-progress state is also ignored.
pub fn google_login_progress_text(
    login: &GoogleLoginView,
    watched_attempt: Option<u64>,
) -> Option<String> {
    let attempt = watched_attempt?;
    if login.attempt != attempt || !login.in_progress {
        return None;
    }
    // No premature browser promise: the attempt is accepted before the OAuth
    // worker has necessarily started, and an absent JSON refuses it before
    // any browser launch. The short header hint states only the wait.
    Some(if login.account.is_some() {
        "Вход Google: ожидается подтверждение повторного входа…".to_owned()
    } else {
        "Вход Google: ожидается подтверждение…".to_owned()
    })
}

/// Success notice after the explicit «Выбрать JSON клиента…» selection. The
/// adapter's client cache is per process: a path selected before its first
/// load works for the first login without restart; a replacement after a
/// client was already loaded must clearly ask for a W-Clock restart instead
/// of silently using the old client. Pure and unit-tested.
pub fn google_setup_saved_notice(restart_required: bool) -> Notice {
    if restart_required {
        Notice::warning(
            "JSON клиента Desktop проверен и путь сохранён. Сейчас в этом запуске уже загружен прежний клиент — перезапустите W-Clock, затем нажмите «Подключить Google…».",
        )
    } else {
        Notice::success(
            "JSON клиента Desktop проверен и путь сохранён. Теперь нажмите «Подключить Google…» — браузер откроется для входа.",
        )
    }
}

/// Short header-hint (next to the Google buttons) version of the JSON setup
/// result: success with the next step, or the explicit restart request for
/// the already loaded client cache. Never promises the browser by itself.
pub fn google_setup_saved_hint(restart_required: bool) -> &'static str {
    if restart_required {
        "JSON клиента Desktop сохранён. Перезапустите W-Clock, затем нажмите «Подключить Google…»."
    } else {
        "JSON клиента Desktop сохранён. Теперь нажмите «Подключить Google…»."
    }
}

/// Short header-hint result of a terminal Google sign-in error. Every
/// configuration failure gets the exact actionable sentence pointing to
/// «Выбрать JSON клиента…»; cancellation gets its own calm wording.
pub fn google_login_hint_error(error: &GoogleLoginError) -> String {
    match error {
        GoogleLoginError::Cancelled => "Вход Google отменён.".to_owned(),
        GoogleLoginError::Configuration(_) => GOOGLE_CONFIG_REFUSAL_HINT.to_owned(),
        other => format!(
            "Вход Google не завершён: {}.",
            describe_google_login_error(other)
        ),
    }
}

/// One complete Google calendar row: subscription mark, cleaned name, status,
/// the last success time and copy age, the safe error and retry deadline.
pub fn google_collection_row(collection: &GoogleCalendarView, sampled_at: SystemTime) -> String {
    let mark = if collection.selected { "✓" } else { "○" };
    let mut parts: Vec<String> = vec![collection_status_text(collection.status).to_owned()];
    if collection.selected && !collection.visible {
        parts.push("скрыт на часах".to_owned());
    }
    if collection.status == CollectionStatus::Ready && collection.week.is_some() {
        if collection.instances.is_empty() {
            parts.push("событий на этой неделе нет".to_owned());
        } else {
            parts.push(format!("событий на этой неделе: {}", collection.instances.len()));
        }
    }
    if collection.selected
        && collection.week.is_some()
        && collection.status == CollectionStatus::Failed
    {
        parts.push("показана прежняя копия".to_owned());
    }
    match collection.last_success_at {
        Some(at) => {
            let age = collection
                .last_success_age
                .map(|age| format!("{} назад", format_age(age)))
                .unwrap_or_else(|| "давность неизвестна".to_owned());
            parts.push(format!("успех: {} ({age})", format_utc_time(at)));
        }
        None => {
            if collection.selected {
                parts.push("успеха ещё не было".to_owned());
            }
        }
    }
    if let Some(error) = &collection.error {
        parts.push(format!("ошибка: {}", describe_google_calendar_error(error)));
    }
    if let Some(next) = collection.next_attempt_at {
        parts.push(format!(
            "срок повтора: {}",
            relative_deadline(next, sampled_at)
        ));
    }
    format!(
        "{mark} {} — {}",
        clean_collection_name(collection.display_name.as_deref()),
        parts.join("; ")
    )
}

/// One Google account row: numbered safe label plus the most important state.
pub fn google_account_row(account: &GoogleAccountView, index: usize, sampled_at: SystemTime) -> String {
    let mut parts: Vec<String> = Vec::new();
    if account.deleting {
        parts.push("удаление не завершено — нажмите «Повторить отключение»".to_owned());
    } else if account.auth_state == GoogleAuthState::LoginRequired {
        parts.push("нужен повторный вход Google".to_owned());
    } else if account.auth_state == GoogleAuthState::RotationPending {
        if account.in_flight {
            parts.push("обновляется доступ…".to_owned());
        } else {
            parts.push("обновление доступа не завершено — войдите снова".to_owned());
        }
    } else if account.paused {
        parts.push("пауза".to_owned());
    } else if account.in_flight {
        parts.push("обновляется…".to_owned());
    } else if let Some(error) = &account.error {
        parts.push(format!("ошибка: {}", describe_google_account_error(error)));
    } else {
        parts.push(format!("интервал {} мин", account.interval_minutes));
    }
    if account.storage_error.is_some() {
        parts.push("ошибка записи хранилища".to_owned());
    }
    if let Some(until) = account.retry_after_until {
        parts.push(format!(
            "ограничение запросов {}",
            relative_deadline(until, sampled_at)
        ));
    }
    if account.deleting {
        parts.push(format!("календарей было: {}", account.calendars.len()));
    }
    format!("{} — {}", google_account_numbered_label(index, account), parts.join("; "))
}

/// Selected-account summary for a Google account: authorization, pause,
/// interval, attempt, full-success time, copy age, retry and storage errors.
pub fn google_account_details(
    account: &GoogleAccountView,
    index: usize,
    sampled_at: SystemTime,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("{}.", google_account_numbered_label(index, account)));
    if account.deleting {
        lines.push(
            "Удаление не завершено: локальные данные ещё не удалены. Нажмите «Повторить отключение»."
                .to_owned(),
        );
    } else if account.auth_state == GoogleAuthState::LoginRequired {
        lines.push(
            "Состояние: нужен повторный вход Google. Нажмите «Войти в Google снова»."
                .to_owned(),
        );
    } else if account.auth_state == GoogleAuthState::RotationPending {
        if account.in_flight {
            lines.push("Состояние: идёт обновление доступа Google…".to_owned());
        } else {
            lines.push(
                "Состояние: обновление доступа не завершено, результат потерян. Нажмите «Войти в Google снова»."
                    .to_owned(),
            );
        }
    } else if account.paused {
        lines.push("Состояние: пауза (автоматические обновления остановлены).".to_owned());
    } else if account.in_flight {
        lines.push("Состояние: идёт обновление…".to_owned());
    } else {
        lines.push("Состояние: автообновление включено.".to_owned());
    }
    let selected_count = account.calendars.iter().filter(|calendar| calendar.selected).count();
    lines.push(format!(
        "Интервал: {} мин. Подписок: {} из {}.",
        account.interval_minutes,
        selected_count,
        account.calendars.len()
    ));
    match account.last_attempt_at {
        Some(at) => lines.push(format!(
            "Последняя попытка: {} ({} назад).",
            format_utc_time(at),
            format_age(sampled_at.duration_since(at).unwrap_or(Duration::ZERO))
        )),
        None => lines.push("Последняя попытка: ещё не было.".to_owned()),
    }
    match (account.last_full_success, account.last_full_success_age) {
        (Some(at), Some(age)) => lines.push(format!(
            "Последнее полное успешное обновление: {} ({} назад).",
            format_utc_time(at),
            format_age(age)
        )),
        (Some(at), None) => lines.push(format!(
            "Последнее полное успешное обновление: {} (давность неизвестна).",
            format_utc_time(at)
        )),
        (None, _) => lines.push("Последнее полное успешное обновление: ещё не было.".to_owned()),
    }
    let newest_copy = account
        .calendars
        .iter()
        .filter_map(|calendar| calendar.last_success_at.map(|at| (at, calendar.last_success_age)))
        .max_by_key(|(at, _)| *at);
    match newest_copy {
        Some((at, Some(age))) => lines.push(format!(
            "Последняя копия: {} (возраст {}).",
            format_utc_time(at),
            format_age(age)
        )),
        Some((at, None)) => lines.push(format!(
            "Последняя копия: {} (возраст неизвестен).",
            format_utc_time(at)
        )),
        None => lines.push("Копий для показанной недели пока нет.".to_owned()),
    }
    match account.next_refresh_at {
        Some(at)
            if !account.paused
                && account.auth_state == GoogleAuthState::Active
                && !account.deleting =>
        {
            lines.push(format!(
                "Следующее обновление: {}.",
                relative_deadline(at, sampled_at)
            ))
        }
        _ => lines.push("Следующее обновление: не запланировано.".to_owned()),
    }
    if let Some(until) = account.retry_after_until {
        lines.push(format!(
            "Ограничение запросов: повтор не раньше, чем {}.",
            relative_deadline(until, sampled_at)
        ));
    }
    if let Some(error) = &account.error {
        lines.push(format!("Ошибка: {}.", describe_google_account_error(error)));
    }
    if let Some(failure) = account.storage_error {
        lines.push(format!(
            "Ошибка записи: {}.",
            describe_storage_failure(failure)
        ));
    }
    lines.join("\n")
}

/// One complete calendar row: subscription mark, cleaned name, status, the
/// last success time and age, the last error and the next retry deadline.
pub fn collection_row(collection: &CollectionView, sampled_at: SystemTime) -> String {
    let mark = if collection.selected { "✓" } else { "○" };
    let mut parts: Vec<String> = vec![collection_status_text(collection.status).to_owned()];
    if collection.selected && !collection.visible {
        parts.push("скрыт на часах".to_owned());
    }
    if collection.status == CollectionStatus::Ready {
        if let Some(snapshot) = &collection.snapshot {
            if snapshot.events.is_empty() {
                parts.push("событий на этой неделе нет".to_owned());
            } else {
                parts.push(format!("событий на этой неделе: {}", snapshot.events.len()));
            }
        }
    }
    if collection.selected
        && collection.snapshot.is_some()
        && collection.status == CollectionStatus::Failed
    {
        parts.push("показана прежняя копия".to_owned());
    }
    match collection.last_success_at {
        Some(at) => {
            let age = collection
                .last_success_age
                .map(|age| format!("{} назад", format_age(age)))
                .unwrap_or_else(|| "давность неизвестна".to_owned());
            parts.push(format!("успех: {} ({age})", format_utc_time(at)));
        }
        None => {
            if collection.selected {
                parts.push("успеха ещё не было".to_owned());
            }
        }
    }
    if let Some(error) = &collection.error {
        parts.push(format!("ошибка: {}", describe_calendar_error(error)));
    }
    if let Some(next) = collection.next_attempt_at {
        parts.push(format!(
            "срок повтора: {}",
            relative_deadline(next, sampled_at)
        ));
    }
    format!(
        "{mark} {} — {}",
        clean_collection_name(collection.display_name.as_deref()),
        parts.join("; ")
    )
}

/// One account row: normalized login plus the most important state word. Key
/// and login are the stable identity; the list index is never an identity.
pub fn account_row(profile: &ProfileView, sampled_at: SystemTime) -> String {
    let mut parts: Vec<String> = Vec::new();
    if profile.deleting {
        parts.push("удаление не завершено — нажмите «Повторить отключение»".to_owned());
    } else if profile.in_flight {
        parts.push("обновляется…".to_owned());
    } else if !profile.authorized {
        parts.push("нужен повторный вход (401)".to_owned());
    } else if profile.paused {
        parts.push("пауза".to_owned());
    } else if let Some(error) = &profile.last_error {
        parts.push(format!("ошибка: {}", describe_calendar_error(error)));
    } else {
        parts.push(format!("интервал {} мин", profile.interval_minutes));
    }
    if !profile.deleting && profile.recovering {
        parts.push("после сбоя перепроверяет данные".to_owned());
    }
    if profile.storage_error.is_some() {
        parts.push("ошибка записи хранилища".to_owned());
    }
    if let Some(until) = profile.retry_after_until {
        parts.push(format!(
            "ограничение запросов {}",
            relative_deadline(until, sampled_at)
        ));
    }
    if profile.deleting {
        parts.push(format!(
            "подписок было: {}",
            profile.collections.len()
        ));
    }
    format!("{} — {}", profile.login(), parts.join("; "))
}

/// The selected-account summary. Every optional field is shown only when the
/// view actually carries it (the dialog never invents success or a deadline).
pub fn account_details(profile: &ProfileView, sampled_at: SystemTime) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("Аккаунт: {}", profile.login()));
    if profile.deleting {
        lines.push(
            "Удаление не завершено: локальные данные ещё не удалены. Нажмите «Повторить отключение»."
                .to_owned(),
        );
    } else if !profile.authorized {
        lines.push("Состояние: нужен повторный вход (401). Автообновление остановлено до входа.".to_owned());
    } else if profile.paused {
        lines.push("Состояние: пауза (автоматические обновления остановлены).".to_owned());
    } else if profile.in_flight {
        lines.push("Состояние: идёт обновление…".to_owned());
    } else {
        lines.push("Состояние: автообновление включено.".to_owned());
    }
    lines.push(format!(
        "Интервал: {} мин. Подписок: {} из {}.",
        profile.interval_minutes,
        profile.selected_count(),
        profile.collections.len()
    ));
    if profile.recovering {
        lines.push("После прерванного обновления данные перепроверяются.".to_owned());
    }
    match profile.last_attempt_at {
        Some(at) => lines.push(format!(
            "Последняя попытка: {} ({} назад).",
            format_utc_time(at),
            format_age(sampled_at.duration_since(at).unwrap_or(Duration::ZERO))
        )),
        None => lines.push("Последняя попытка: ещё не было.".to_owned()),
    }
    match profile.next_refresh_at {
        Some(at) if !profile.paused && profile.authorized && !profile.deleting => {
            lines.push(format!(
                "Следующее обновление: {}.",
                relative_deadline(at, sampled_at)
            ))
        }
        _ => lines.push("Следующее обновление: не запланировано.".to_owned()),
    }
    if let Some(until) = profile.retry_after_until {
        lines.push(format!(
            "Ограничение запросов: повтор не раньше, чем {}.",
            relative_deadline(until, sampled_at)
        ));
    }
    if let Some(error) = &profile.last_error {
        lines.push(format!(
            "Ошибка: {}.",
            describe_calendar_error(error)
        ));
    }
    if let Some(failure) = profile.storage_error {
        lines.push(format!(
            "Ошибка записи: {}.",
            describe_storage_failure(failure)
        ));
    }
    lines.join("\n")
}

/// Zone state shown above the message area. A present zone is a verified
/// binding (IANA + Windows id and verified Monday); None says only the
/// calendar projection is hidden, with the main window's reason when known.
pub fn zone_text(view: &CalendarView, zone_reason: Option<&str>) -> String {
    match &view.zone {
        Some(zone) => format!(
            "Часовой пояс: {} (Windows: {}). Неделя с {} подтверждена.",
            zone.iana_id(),
            zone.windows_id(),
            zone.calendar_week().monday().format("%d.%m.%Y")
        ),
        None => match zone_reason {
            Some(reason) if !reason.trim().is_empty() => format!(
                "Часовой пояс не подтверждён: {reason}. Календарные полосы скрыты, расписания не затронуты."
            ),
            _ => "Часовой пояс ещё не подтверждён — календарные полосы скрыты, расписания не затронуты."
                .to_owned(),
        },
    }
}

/// Any storage-level or command-level problem carried by the view: the latest
/// coordinator notice plus every per-account storage_error. None when clean.
/// Kept as the whole-view summary (tests); the dialog renders the page-scoped
/// provider_storage_alert so one provider's failure never leaks to the other.
#[allow(dead_code)]
pub fn storage_alert(view: &CalendarView) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    if let Some(notice) = &view.notice {
        lines.push(format!("Сообщение хранилища календарей: {}", notice.text));
    }
    for profile in &view.profiles {
        if let Some(failure) = profile.storage_error {
            lines.push(format!(
                "{}: {}.",
                profile.login(),
                describe_storage_failure(failure)
            ));
        }
    }
    for (index, account) in view.google_accounts.iter().enumerate() {
        if let Some(failure) = account.storage_error {
            lines.push(format!(
                "{}: {}.",
                google_account_numbered_label(index, account),
                describe_storage_failure(failure)
            ));
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

// ---- dialog state: pure transitions driven by the immutable view -----------

/// Result of the login button: whether the password edit must be cleared.
#[derive(Clone, PartialEq, Eq)]
pub enum LoginAttempt {
    /// The coordinator accepted the command. The password field is cleared.
    Queued(ProfileKey),
    /// The fields did not pass validation; the dialog shows this text.
    Invalid(String),
    /// The bounded mailbox refused the command (Full/Stopped).
    Rejected(CommandRejected),
}

impl LoginAttempt {
    pub fn clears_password(&self) -> bool {
        matches!(self, LoginAttempt::Queued(_))
    }
}

impl fmt::Debug for LoginAttempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoginAttempt::Queued(_) => f.write_str("LoginAttempt::Queued(<redacted>)"),
            LoginAttempt::Invalid(_) => f.write_str("LoginAttempt::Invalid(<redacted>)"),
            LoginAttempt::Rejected(rejected) => {
                write!(f, "LoginAttempt::Rejected({rejected:?})")
            }
        }
    }
}

/// Dialog-owned Google selection and sign-in tracking. The selection is by
/// stable key, never by list index; commands and draft rows are always rebuilt
/// from the fresh view's live session generation. login_watch remembers one
/// own attempt and the window generation that started it.
#[derive(Default)]
pub struct GoogleDialogState {
    pub selected_account: Option<GoogleAccountKey>,
    pub selected_calendar: Option<GoogleCalendarId>,
    /// Armed confirmation bound to the exact live CalendarSession (account +
    /// generation), not only the stable key. A reconnect resets it.
    pub confirm_disconnect: Option<CalendarSession>,
    pub pending_disconnect: Option<GoogleAccountKey>,
    login_watch: Option<GoogleLoginWatch>,
}

impl GoogleDialogState {
    /// Attempt id of the sign-in this dialog started and still watches.
    pub fn login_attempt(&self) -> Option<u64> {
        self.login_watch.as_ref().map(|watch| watch.attempt)
    }

    /// Window generation that started the watched sign-in.
    pub fn login_attempt_generation(&self) -> Option<u64> {
        self.login_watch.as_ref().map(|watch| watch.generation)
    }
}

struct GoogleLoginWatch {
    attempt: u64,
    generation: u64,
    handle: GoogleLoginStart,
}

/// The two account-manager pages of the ONE dialog. Each page has its own
/// account/calendar selection, its own notice and its own sign-in form; the
/// tab switch is a pure state change that never queues a command or starts a
/// sign-in by itself. Both selections live side by side, so returning to a
/// page restores exactly what the user had there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum CalendarPage {
    #[default]
    Yandex,
    Google,
}

impl CalendarPage {
    pub fn index(self) -> usize {
        match self {
            CalendarPage::Yandex => 0,
            CalendarPage::Google => 1,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            CalendarPage::Yandex => "Яндекс",
            CalendarPage::Google => "Google",
        }
    }
}

/// The whole non-Win32 state of the dialog. Identity is held by ProfileKey
/// (provider + normalized login), never by a list index or a transient
/// ProfileId, so a view update cannot silently retarget an action.
#[derive(Default)]
pub struct DialogState {
    /// Current tab. Default is Yandex (the pre-tab opening behaviour).
    pub page: CalendarPage,
    pub selected_account: Option<ProfileKey>,
    pub selected_calendar: Option<Url>,
    /// Armed by the first "Отключить…" click; the second click (the same
    /// button now reading "Подтвердить отключение") sends the command.
    pub confirm_disconnect: Option<ProfileKey>,
    pub pending_disconnect: Option<ProfileKey>,
    /// Last notice of EACH page, indexed by CalendarPage::index(). A notice
    /// raised on one page is never rendered on the other one.
    pub notices: [Option<Notice>; 2],
    /// Short Google-page status shown in the header setup hint next to the
    /// Google buttons: a login progress/result or a JSON setup result. Only
    /// Google login/setup paths write it; an unrelated notice never does.
    pub google_hint: Option<String>,
    /// Dialog-owned appearance draft (T-009). It is aligned with every fresh
    /// view and never written except through the one atomic coordinator command.
    pub appearance_draft: Option<CalendarAppearanceDraft>,
    /// The last appearance update queued to the coordinator; its unique
    /// `request` id is the receipt key, not the view data or a clock value.
    pub appearance_pending: Option<AppearanceUpdate>,
    /// True while the main window shows this dialog's draft in preview.
    pub appearance_previewing: bool,
    /// Separate Google selection, confirmation and sign-in watch (T-007).
    pub google: GoogleDialogState,
}

impl fmt::Debug for DialogState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DialogState")
            .field("page", &self.page)
            .field("selected_account", &self.selected_account.as_ref().map(|_| "<redacted>"))
            .field("selected_calendar", &self.selected_calendar.as_ref().map(|_| "<redacted>"))
            .field("pending_disconnect", &self.pending_disconnect.as_ref().map(|_| "<redacted>"))
            .field("confirm_disconnect", &self.confirm_disconnect.as_ref().map(|_| "<redacted>"))
            .field("appearance_rows", &self.appearance_draft.as_ref().map(|d| d.collections.len()))
            .field("appearance_pending", &self.appearance_pending.is_some())
            .field("appearance_previewing", &self.appearance_previewing)
            .field("google_selected", &self.google.selected_account.as_ref().map(|_| "<redacted>"))
            .field("google_calendar_selected", &self.google.selected_calendar.as_ref().map(|_| "<redacted>"))
            .field("google_login_attempt", &self.google.login_attempt())
            .field("google_hint", &self.google_hint.is_some())
            .field("notice_level", &self.notice().map(|n| n.level))
            .field("google_notice_level", &self.notice_for(CalendarPage::Google).map(|n| n.level))
            .finish()
    }
}

impl DialogState {
    fn set_notice(&mut self, notice: Notice) -> Notice {
        self.set_notice_for(self.page, notice)
    }

    /// Set an ordinary page notice AND the dedicated Google header hint.
    /// Used only by Google login/setup paths: other notices never touch it.
    fn google_hint_notice(&mut self, notice: Notice) -> Notice {
        self.google_hint = Some(notice.text.clone());
        self.set_notice(notice)
    }

    fn set_notice_for(&mut self, page: CalendarPage, notice: Notice) -> Notice {
        self.notices[page.index()] = Some(notice.clone());
        notice
    }

    /// The notice currently shown on the active page.
    pub fn notice(&self) -> Option<&Notice> {
        self.notice_for(self.page)
    }

    /// The notice of one exact page (pure, testable).
    pub fn notice_for(&self, page: CalendarPage) -> Option<&Notice> {
        self.notices[page.index()].as_ref()
    }

    /// The permanent tab switch. It changes the visible page and keeps the
    /// selections, drafts and an own Google login watch. LEAVING a page
    /// disarms any "Подтвердить отключение" confirmation: the account may have
    /// changed while that page was hidden, so the user must arm it again on
    /// return. (The only thing the page change discards is that confirmation.)
    pub fn set_page(&mut self, page: CalendarPage) {
        if self.page != page {
            self.confirm_disconnect = None;
            self.google.confirm_disconnect = None;
        }
        self.page = page;
    }

    /// True when the active page is Google (and its commands are the target).
    pub fn is_google_page(&self) -> bool {
        self.page == CalendarPage::Google
    }

    /// The selected account in this exact view, matched by stable key.
    pub fn selected_profile<'a>(&self, view: &'a CalendarView) -> Option<&'a ProfileView> {
        view.profile_by_key(self.selected_account.as_ref()?)
    }

    /// The highlighted collection of the selected account in this exact view.
    pub fn selected_collection<'a>(&self, view: &'a CalendarView) -> Option<&'a CollectionView> {
        let profile = self.selected_profile(view)?;
        let href = self.selected_calendar.as_ref()?;
        profile.collection(href)
    }

    /// Whether the active page's selected calendar row is subscribed. The
    /// explicit "Подключить календарь" / "Отключить календарь" button uses
    /// this factual value, never a checkbox bit of its own.
    pub fn selected_subscription(&self, view: &CalendarView) -> Option<bool> {
        if self.is_google_page() {
            self.selected_google_calendar(view).map(|(_, calendar)| calendar.selected)
        } else {
            self.selected_collection(view).map(|collection| collection.selected)
        }
    }

    /// The selected Google account in this exact view, matched by stable key.
    pub fn selected_google_account<'a>(&self, view: &'a CalendarView) -> Option<&'a GoogleAccountView> {
        view.google_account(self.google.selected_account.as_ref()?)
    }

    /// The highlighted Google calendar of the selected Google account.
    pub fn selected_google_calendar<'a>(
        &self,
        view: &'a CalendarView,
    ) -> Option<(&'a GoogleAccountView, &'a GoogleCalendarView)> {
        let account = self.selected_google_account(view)?;
        let calendar_id = self.google.selected_calendar.as_ref()?;
        let calendar = account.calendars.iter().find(|calendar| &calendar.calendar_id == calendar_id)?;
        Some((account, calendar))
    }

    /// Position of the selected Google account in this view's numbered labels.
    pub fn selected_google_index(&self, view: &CalendarView) -> Option<usize> {
        let account = self.google.selected_account.as_ref()?;
        view.google_accounts.iter().position(|candidate| &candidate.account == account)
    }

    /// The live collection target of the selected Google calendar, always
    /// rebuilt from this exact fresh view (session generation included).
    pub fn selected_google_target(&self, view: &CalendarView) -> Option<CalendarCollectionTarget> {
        let (account, calendar) = self.selected_google_calendar(view)?;
        CalendarCollectionTarget::new(
            account.calendar_session(),
            calendar.collection_key(&account.account),
        )
    }

    /// True when the active page is Google. Both pages keep their own
    /// selection at once, so the page — never "who happens to be selected" —
    /// decides to which provider a command belongs.
    pub fn google_owns_selection(&self, _view: &CalendarView) -> bool {
        self.is_google_page()
    }

    /// React to a newly published immutable view. Returns a notice the UI
    /// should display (it is also stored) when a pending disconnect resolved:
    /// the profile is gone (recorded) or turned out to be a pending deletion.
    /// Login outcomes are NOT inferred here: a moved last_attempt_at can be a
    /// REPORT, an old profile's auto cycle, or a single collection failure.
    /// The account row/details show the factual authorized/401/storage state.
    pub fn observe(&mut self, view: &CalendarView) -> Option<Notice> {
        // (page this notice belongs to, notice). A notice produced by one
        // provider's account is never stored for the other page.
        let mut out: Option<(CalendarPage, Notice)> = None;
        // Keep the appearance draft bound to the identities of this view: a
        // changed principal/ProfileId is a new identity and never inherits old
        // edits; a vanished account/collection is dropped without touching the
        // view. If rows disappeared while a preview was active, the main
        // ShellState preview copy is stale: mark it ended so its owner clears
        // the copy instead of keeping a draft that can target nothing.
        let was_appearance_previewing = self.appearance_previewing;
        let rows_disappeared = match &mut self.appearance_draft {
            Some(draft) => draft.reconcile_with_view(view),
            None => {
                self.appearance_draft = Some(CalendarAppearanceDraft::from_view(view));
                false
            }
        };
        if was_appearance_previewing && rows_disappeared {
            self.appearance_previewing = false;
            out = Some((
                self.page,
                Notice::warning(
                    "Предпросмотр снят: состав календарей изменился. Черновик сохранён.",
                ),
            ));
        }

        if let Some(key) = self.pending_disconnect.clone() {
            match view.profile_by_key(&key) {
                None => {
                    self.pending_disconnect = None;
                    out = Some((
                        CalendarPage::Yandex,
                        Notice::success("Аккаунт отключён: его локальные данные удалены."),
                    ));
                    if self.selected_account.as_ref() == Some(&key) {
                        self.selected_account = None;
                        self.selected_calendar = None;
                    }
                }
                Some(profile) if profile.deleting => {
                    self.pending_disconnect = None;
                    out = Some((
                        CalendarPage::Yandex,
                        Notice::warning(
                            "Удаление не завершено: локальные данные аккаунта ещё не удалены. Нажмите «Повторить отключение».",
                        ),
                    ));
                }
                Some(_) => {
                    // The coordinator has not processed the command yet.
                }
            }
        }

        // The Google disconnect is confirmed the same way: only a view without
        // that account after the command proves the local record was removed.
        if let Some(key) = self.google.pending_disconnect.clone() {
            match view.google_account(&key) {
                None => {
                    self.google.pending_disconnect = None;
                    out = Some((
                        CalendarPage::Google,
                        Notice::success(
                            "Google-аккаунт отключён: его локальные данные и доступ удалены.",
                        ),
                    ));
                    if self.google.selected_account.as_ref() == Some(&key) {
                        self.google.selected_account = None;
                        self.google.selected_calendar = None;
                    }
                }
                Some(account) if account.deleting => {
                    self.google.pending_disconnect = None;
                    out = Some((
                        CalendarPage::Google,
                        Notice::warning(
                            "Удаление Google-аккаунта не завершено: локальные данные ещё не удалены. Нажмите «Повторить отключение».",
                        ),
                    ));
                }
                Some(_) => {
                    // The coordinator has not processed the command yet.
                }
            }
        }

        if let Some(key) = &self.selected_account {
            if view.profile_by_key(key).is_none() {
                self.selected_account = None;
                self.selected_calendar = None;
            }
        }
        if self.selected_calendar.is_some()
            && self
                .selected_account
                .as_ref()
                .and_then(|key| view.profile_by_key(key))
                .and_then(|profile| profile.collection(self.selected_calendar.as_ref()?))
                .is_none()
        {
            self.selected_calendar = None;
        }
        if let Some(key) = &self.google.selected_account {
            if view.google_account(key).is_none() {
                self.google.selected_account = None;
                self.google.selected_calendar = None;
            }
        }
        if let Some(id) = &self.google.selected_calendar {
            let still_there = self
                .google
                .selected_account
                .as_ref()
                .and_then(|key| view.google_account(key))
                .is_some_and(|account| {
                    account.calendars.iter().any(|calendar| &calendar.calendar_id == id)
                });
            if !still_there {
                self.google.selected_calendar = None;
            }
        }

        if let Some(key) = &self.confirm_disconnect {
            let still_selected = self.selected_account.as_ref() == Some(key);
            let still_confirmable = view
                .profile_by_key(key)
                .is_some_and(|profile| !profile.deleting && profile.profile.is_some());
            if !still_selected || !still_confirmable {
                self.confirm_disconnect = None;
            }
        }
        if let Some(confirm) = self.google.confirm_disconnect.clone() {
            // The armed confirmation belongs to that exact live generation: a
            // reconnect with the same stable key must never delete the new session.
            let still_confirmable = self.selected_google_account(view).is_some_and(|account| {
                !account.deleting && confirm.is_current(&account.calendar_session())
            });
            if !still_confirmable {
                self.google.confirm_disconnect = None;
            }
        }

        // Confirmed ONLY by the receipt of this exact command id. Later view
        // publications keep that receipt, while an unrelated notice change, an
        // identical clock-time failure or a vanished collection proves nothing
        // either way. A refusal still unlocks the UI and keeps the draft.
        if let Some(pending) = self.appearance_pending.clone() {
            if let Some(receipt) = view
                .appearance_receipt
                .as_ref()
                .filter(|receipt| receipt.request == pending.request)
            {
                self.appearance_pending = None;
                match &receipt.outcome {
                    Ok(()) => {
                        self.appearance_draft = Some(CalendarAppearanceDraft::from_view(view));
                        self.appearance_previewing = false;
                        out = Some((self.page, Notice::success("Оформление сохранено.")));
                    }
                    Err(detail) => {
                        out = Some((
                            self.page,
                            Notice::error(format!("Оформление не сохранено: {detail}")),
                        ));
                    }
                }
            }
        }

        if let Some((page, notice)) = &out {
            self.set_notice_for(*page, notice.clone());
        }
        out.map(|(_, notice)| notice)
    }

    /// Keep BOTH pages' selections by identity across a rebuilt list: each
    /// provider falls back only to its own first account. A valid selection
    /// on one page is never overwritten or cleared by the other page.
    pub fn ensure_selection(&mut self, view: &CalendarView) {
        let previous_yandex = self.selected_account.clone();
        let previous_google = self.google.selected_account.clone();

        // Drop only stale provider keys.
        if self
            .selected_account
            .as_ref()
            .is_some_and(|key| view.profile_by_key(key).is_none())
        {
            self.selected_account = None;
            self.selected_calendar = None;
        }
        if self
            .google
            .selected_account
            .as_ref()
            .is_some_and(|key| view.google_account(key).is_none())
        {
            self.google.selected_account = None;
            self.google.selected_calendar = None;
        }
        // Independent fallbacks: each page falls back to its OWN first account.
        if self.selected_account.is_none() {
            if let Some(first) = view.profiles.first() {
                self.selected_account = Some(first.key.clone());
                self.selected_calendar = None;
            }
        }
        if self.google.selected_account.is_none() {
            if let Some(first) = view.google_accounts.first() {
                self.google.selected_account = Some(first.account.clone());
                self.google.selected_calendar = None;
            }
        }
        if let Some(key) = &self.selected_account {
            let exists = view
                .profile_by_key(key)
                .map(|profile| match &self.selected_calendar {
                    Some(href) => profile.collection(href).is_some(),
                    None => true,
                })
                .unwrap_or(false);
            if !exists {
                self.selected_calendar = None;
            }
        }
        if let Some(key) = &self.google.selected_account {
            let exists = view
                .google_account(key)
                .map(|account| match &self.google.selected_calendar {
                    Some(id) => account.calendars.iter().any(|calendar| &calendar.calendar_id == id),
                    None => true,
                })
                .unwrap_or(false);
            if !exists {
                self.google.selected_calendar = None;
            }
        }
        // A fallback to another account must never inherit an armed
        // "Подтвердить отключение" of the previous account (per page).
        if self.selected_account != previous_yandex {
            self.confirm_disconnect = None;
        }
        if self.google.selected_account != previous_google {
            self.google.confirm_disconnect = None;
        }
        // A new Google session generation clears an armed confirmation even
        // though its stable account key stayed the same.
        if let Some(confirm) = self.google.confirm_disconnect.clone() {
            let still_live = self.selected_google_account(view).is_some_and(|account| {
                !account.deleting && confirm.is_current(&account.calendar_session())
            });
            if !still_live {
                self.google.confirm_disconnect = None;
            }
        }
    }

    /// Validate and queue a login. On Queued the key becomes the selection so
    /// the account appears selected when the view catches up. The password is
    /// not stored here at all; LoginAttempt tells the UI to clear its edit.
    pub fn attempt_login(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
        login: &str,
        password: &str,
    ) -> LoginAttempt {
        self.confirm_disconnect = None;
        let credentials = match validate_credentials(login, password) {
            Ok(credentials) => credentials,
            Err(message) => {
                let attempt = LoginAttempt::Invalid(message.clone());
                self.set_notice(Notice::warning(message));
                return attempt;
            }
        };
        let key = ProfileKey::yandex(login.trim());
        if view.profile_by_key(&key).is_some_and(|p| p.deleting) {
            let message = "Удаление этого аккаунта не завершено. Сначала нажмите «Повторить отключение», затем войдите снова.".to_owned();
            self.set_notice(Notice::warning(message.clone()));
            return LoginAttempt::Invalid(message);
        }
        match commands.login(credentials) {
            Ok(()) => {
                self.pending_disconnect = None;
                self.selected_account = Some(key.clone());
                self.selected_calendar = None;
                // The Google page keeps its own selection: the pages are
                // independent and a Yandex login never retargets it.
                // Only the local mailbox accepted the command. The dialog
                // never claims that Yandex accepted the password: the view's
                // authorized/401/storage state is the only source of truth.
                self.set_notice(Notice::info(
                    "Команда входа поставлена в очередь. Состояние аккаунта появится после ответа Яндекса.",
                ));
                LoginAttempt::Queued(key)
            }
            Err(rejected) => {
                self.set_notice(Notice::error(rejection_text(rejected)));
                LoginAttempt::Rejected(rejected)
            }
        }
    }

    fn actionable_profile<'a>(&self, view: &'a CalendarView) -> Result<&'a ProfileView, Notice> {
        let Some(profile) = self.selected_profile(view) else {
            return Err(Notice::warning("Сначала выберите аккаунт в списке."));
        };
        if profile.deleting || profile.profile.is_none() {
            return Err(Notice::warning(
                "Аккаунт уже удаляется: доступно только «Повторить отключение».",
            ));
        }
        Ok(profile)
    }

    /// Pause or resume automatic requests of the selected account.
    pub fn set_paused(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
        paused: bool,
    ) -> Notice {
        if self.google_owns_selection(view) {
            return self.google_set_paused(commands, view, paused);
        }
        self.confirm_disconnect = None;
        let profile = match self.actionable_profile(view) {
            Ok(profile) => profile,
            Err(notice) => return self.set_notice(notice),
        };
        let Some(id) = profile.profile else {
            return self.set_notice(Notice::warning("Аккаунт уже удаляется."));
        };
        if profile.paused == paused {
            return self.set_notice(Notice::info(if paused {
                "Пауза уже включена."
            } else {
                "Автообновление уже включено."
            }));
        }
        match commands.set_paused(id, paused) {
            Ok(()) => self.set_notice(Notice::info(if paused {
                "Пауза включена: автоматические обновления остановлены."
            } else {
                "Автообновление включено."
            })),
            Err(rejected) => self.set_notice(Notice::error(rejection_text(rejected))),
        }
    }

    /// Parse and queue the per-account interval (minutes, 1..=1440).
    pub fn set_interval(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
        text: &str,
    ) -> Notice {
        if self.google_owns_selection(view) {
            return self.google_set_interval(commands, view, text);
        }
        self.confirm_disconnect = None;
        let minutes = match parse_interval(text) {
            Ok(minutes) => minutes,
            Err(message) => return self.set_notice(Notice::warning(message)),
        };
        let profile = match self.actionable_profile(view) {
            Ok(profile) => profile,
            Err(notice) => return self.set_notice(notice),
        };
        let Some(id) = profile.profile else {
            return self.set_notice(Notice::warning("Аккаунт уже удаляется."));
        };
        if profile.interval_minutes == minutes {
            return self.set_notice(Notice::info(format!(
                "Интервал уже равен {minutes} мин."
            )));
        }
        match commands.set_interval_minutes(id, minutes) {
            Ok(()) => self.set_notice(Notice::info(format!(
                "Интервал обновления: {minutes} мин."
            ))),
            Err(rejected) => self.set_notice(Notice::error(rejection_text(rejected))),
        }
    }

    /// Subscribe/unsubscribe the highlighted collection. Visibility is edited
    /// only in the separate appearance draft/atomic command, never here.
    pub fn set_selected(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
        selected: bool,
    ) -> Notice {
        if self.google_owns_selection(view) {
            return self.google_set_selected(commands, view, selected);
        }
        self.confirm_disconnect = None;
        let (profile_id, href, was_selected, name) = match self.selected_collection(view) {
            Some(collection) => {
                let Some(profile) = self.selected_profile(view) else {
                    return self.set_notice(Notice::warning("Сначала выберите аккаунт в списке."));
                };
                let Some(id) = profile.profile else {
                    return self.set_notice(Notice::warning("Аккаунт уже удаляется."));
                };
                (
                    id,
                    collection.href.clone(),
                    collection.selected,
                    clean_collection_name(collection.display_name.as_deref()),
                )
            }
            None => {
                return self
                    .set_notice(Notice::warning("Сначала выберите календарь в списке."))
            }
        };
        if was_selected == selected {
            return self.set_notice(Notice::info(if selected {
                "Календарь уже подключён."
            } else {
                "Календарь уже отключён от подписки."
            }));
        }
        match commands.set_selected(profile_id, href, selected) {
            Ok(()) => self.set_notice(Notice::info(if selected {
                format!("Подключение календаря «{name}» запрошено. Дождитесь загрузки: строка покажет результат.")
            } else {
                format!("Отключение календаря «{name}» запрошено. Строка подтвердит результат.")
            })),
            Err(rejected) => self.set_notice(Notice::error(rejection_text(rejected))),
        }
    }

    /// Manual refresh. Pause does not forbid it; the coordinator still
    /// enforces 401 and every Retry-After/backoff deadline.
    pub fn refresh_now(&mut self, commands: &dyn CalendarCommands, view: &CalendarView) -> Notice {
        self.manual_refresh(commands, view, false)
    }

    /// Manual retry after an error: the same guarded command as refresh_now.
    pub fn retry_now(&mut self, commands: &dyn CalendarCommands, view: &CalendarView) -> Notice {
        self.manual_refresh(commands, view, true)
    }

    fn manual_refresh(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
        retry: bool,
    ) -> Notice {
        if self.google_owns_selection(view) {
            return self.google_manual_refresh(commands, view, retry);
        }
        self.confirm_disconnect = None;
        let profile = match self.selected_profile(view) {
            Some(profile) if profile.profile.is_some() && !profile.deleting => profile,
            _ => return self.set_notice(Notice::warning("Сначала выберите аккаунт в списке.")),
        };
        let Some(id) = profile.profile else {
            return self.set_notice(Notice::warning("Аккаунт уже удаляется."));
        };
        if !profile.authorized {
            return self.set_notice(Notice::warning(
                "Нужен повторный вход (401): обновление не запускается до входа.",
            ));
        }
        let result = if retry {
            commands.retry_now(id)
        } else {
            commands.refresh_now(id)
        };
        match result {
            Ok(()) => {
                let mut text = if retry {
                    "Повтор запущен.".to_owned()
                } else {
                    "Ручное обновление запущено.".to_owned()
                };
                if profile.in_flight {
                    text.push_str(" Текущее обновление ещё идёт — запрос объединён с ним.");
                }
                if profile.paused {
                    text.push_str(" Пауза не мешает ручному обновлению.");
                }
                if let Some(until) = profile.retry_after_until {
                    text.push_str(&format!(
                        " Действует ограничение: не раньше, чем {}.",
                        relative_deadline(until, view.sampled_at)
                    ));
                }
                self.set_notice(Notice::info(text))
            }
            Err(rejected) => self.set_notice(Notice::error(rejection_text(rejected))),
        }
    }

    /// The "Отключить…" button. The first click only arms the confirmation
    /// for this exact account key and changes the button (in sync_controls)
    /// to "Подтвердить отключение"; the second click sends the command.
    /// No modal message box and no nested message loop is involved. Any
    /// other action or a selection change disarms it (see the callers).
    pub fn disconnect_click(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
    ) -> Notice {
        if self.google_owns_selection(view) {
            return self.google_disconnect_click(commands, view);
        }
        let profile = match self.actionable_profile(view) {
            Ok(profile) => profile,
            Err(notice) => return self.set_notice(notice),
        };
        let key = profile.key.clone();
        if self.confirm_disconnect.as_ref() == Some(&key) {
            self.confirm_disconnect = None;
            return self.request_disconnect(commands, view);
        }
        self.confirm_disconnect = Some(key);
        self.set_notice(Notice::warning(format!(
            "Подтвердите отключение аккаунта {}: нажмите «Подтвердить отключение» ещё раз. Будут удалены только его локальные данные и подписки; события в Яндексе не изменятся.",
            profile.login()
        )))
    }

    /// Send the disconnect command AFTER the confirmation step. Nothing here
    /// claims success: the notice stays "запрошено" until observe() sees the
    /// view without the profile, i.e. until the atomic replacement was
    /// recorded. A failed write is reported by observe() as pending deletion.
    pub fn request_disconnect(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
    ) -> Notice {
        if self.google_owns_selection(view) {
            return self.google_request_disconnect(commands, view);
        }
        let profile = match self.actionable_profile(view) {
            Ok(profile) => profile,
            Err(notice) => return self.set_notice(notice),
        };
        let key = profile.key.clone();
        match commands.disconnect(key.clone()) {
            Ok(()) => {
                self.pending_disconnect = Some(key);
                self.set_notice(Notice::info(
                    "Удаление локальных данных аккаунта запрошено. Подтверждение появится после записи.",
                ))
            }
            Err(rejected) => self.set_notice(Notice::error(rejection_text(rejected))),
        }
    }

    /// Retry a disconnect whose final atomic replacement failed earlier.
    pub fn retry_disconnect(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
    ) -> Notice {
        if self.google_owns_selection(view) {
            return self.google_retry_disconnect(commands, view);
        }
        let Some(profile) = self.selected_profile(view) else {
            return self.set_notice(Notice::warning("Сначала выберите аккаунт в списке."));
        };
        if !profile.deleting {
            return self.set_notice(Notice::warning(
                "У этого аккаунта нет незавершённого удаления.",
            ));
        }
        let key = profile.key.clone();
        match commands.retry_disconnect(key.clone()) {
            Ok(()) => {
                self.pending_disconnect = Some(key);
                self.set_notice(Notice::info(
                    "Повтор удаления запрошен. Подтверждение появится после записи.",
                ))
            }
            Err(rejected) => self.set_notice(Notice::error(rejection_text(rejected))),
        }
    }

    // ---- T-007 Google account actions -------------------------------------

    fn actionable_google_account<'a>(
        &self,
        view: &'a CalendarView,
    ) -> Result<(&'a GoogleAccountView, usize), Notice> {
        let Some(account) = self.selected_google_account(view) else {
            return Err(Notice::warning("Сначала выберите Google-аккаунт в списке."));
        };
        if account.deleting {
            return Err(Notice::warning(
                "Google-аккаунт уже удаляется: доступно только «Повторить отключение».",
            ));
        }
        let index = self.selected_google_index(view).unwrap_or(0);
        Ok((account, index))
    }

    fn google_set_paused(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
        paused: bool,
    ) -> Notice {
        self.google.confirm_disconnect = None;
        let account = match self.actionable_google_account(view) {
            Ok((account, _)) => account,
            Err(notice) => return self.set_notice(notice),
        };
        if account.paused == paused {
            return self.set_notice(Notice::info(if paused {
                "Пауза уже включена."
            } else {
                "Автообновление уже включено."
            }));
        }
        match commands.google_set_paused(account.calendar_session(), paused) {
            Ok(()) => self.set_notice(Notice::info(if paused {
                "Пауза включена: автоматические обновления остановлены."
            } else {
                "Автообновление включено."
            })),
            Err(rejected) => self.set_notice(Notice::error(rejection_text(rejected))),
        }
    }

    fn google_set_interval(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
        text: &str,
    ) -> Notice {
        self.google.confirm_disconnect = None;
        let minutes = match parse_interval(text) {
            Ok(minutes) => minutes,
            Err(message) => return self.set_notice(Notice::warning(message)),
        };
        let account = match self.actionable_google_account(view) {
            Ok((account, _)) => account,
            Err(notice) => return self.set_notice(notice),
        };
        if account.interval_minutes == minutes {
            return self.set_notice(Notice::info(format!(
                "Интервал уже равен {minutes} мин."
            )));
        }
        match commands.google_set_interval_minutes(account.calendar_session(), minutes) {
            Ok(()) => self.set_notice(Notice::info(format!(
                "Интервал обновления: {minutes} мин."
            ))),
            Err(rejected) => self.set_notice(Notice::error(rejection_text(rejected))),
        }
    }

    fn google_set_selected(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
        selected: bool,
    ) -> Notice {
        self.google.confirm_disconnect = None;
        let Some((account, calendar)) = self.selected_google_calendar(view) else {
            return self.set_notice(Notice::warning("Сначала выберите календарь в списке."));
        };
        if account.deleting {
            return self.set_notice(Notice::warning("Google-аккаунт уже удаляется."));
        }
        let name = clean_collection_name(calendar.display_name.as_deref());
        let was_selected = calendar.selected;
        if was_selected == selected {
            return self.set_notice(Notice::info(if selected {
                "Календарь уже подключён."
            } else {
                "Календарь уже отключён от подписки."
            }));
        }
        let Some(target) = self.selected_google_target(view) else {
            return self.set_notice(Notice::warning("Сначала выберите календарь в списке."));
        };
        match commands.google_set_selected(target, selected) {
            Ok(()) => self.set_notice(Notice::info(if selected {
                format!("Подключение календаря «{name}» запрошено. Дождитесь загрузки: строка покажет результат.")
            } else {
                format!("Отключение календаря «{name}» запрошено. Строка подтвердит результат.")
            })),
            Err(rejected) => self.set_notice(Notice::error(rejection_text(rejected))),
        }
    }

    fn google_manual_refresh(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
        retry: bool,
    ) -> Notice {
        self.google.confirm_disconnect = None;
        let Some(account) = self.selected_google_account(view) else {
            return self.set_notice(Notice::warning("Сначала выберите Google-аккаунт в списке."));
        };
        if account.deleting {
            return self.set_notice(Notice::warning("Google-аккаунт уже удаляется."));
        }
        if account.auth_state == GoogleAuthState::LoginRequired {
            return self.set_notice(Notice::warning(
                "Нужен повторный вход Google: обновление не запускается до входа.",
            ));
        }
        if account.auth_state == GoogleAuthState::RotationPending && !account.in_flight {
            return self.set_notice(Notice::warning(
                "Обновление доступа Google не завершено — нажмите «Войти в Google снова».",
            ));
        }
        let session = account.calendar_session();
        let result = if retry {
            commands.google_retry_now(session)
        } else {
            commands.google_refresh_now(session)
        };
        match result {
            Ok(()) => {
                let mut text = if retry {
                    "Повтор запущен.".to_owned()
                } else {
                    "Ручное обновление запущено.".to_owned()
                };
                if account.in_flight {
                    text.push_str(" Текущее обновление ещё идёт — запрос объединён с ним.");
                }
                if account.paused {
                    text.push_str(" Пауза не мешает ручному обновлению.");
                }
                if let Some(until) = account.retry_after_until {
                    text.push_str(&format!(
                        " Действует ограничение: не раньше, чем {}.",
                        relative_deadline(until, view.sampled_at)
                    ));
                }
                self.set_notice(Notice::info(text))
            }
            Err(rejected) => self.set_notice(Notice::error(rejection_text(rejected))),
        }
    }

    fn google_disconnect_click(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
    ) -> Notice {
        // While this dialog owns an active Google sign-in, disconnect is not
        // even armed: the coordinator cancels the login only after validating
        // the session, so a queued disconnect must not cost us the watch.
        if self.google.login_watch.is_some() {
            return self.set_notice(Notice::warning(
                "Вход Google ещё выполняется. Сначала завершите вход или нажмите «Отменить вход»; затем можно отключить аккаунт.",
            ));
        }
        let (account, index) = match self.actionable_google_account(view) {
            Ok(value) => value,
            Err(notice) => return self.set_notice(notice),
        };
        let session = account.calendar_session();
        if self.google.confirm_disconnect.as_ref() == Some(&session) {
            self.google.confirm_disconnect = None;
            return self.google_request_disconnect(commands, view);
        }
        self.google.confirm_disconnect = Some(session);
        self.set_notice(Notice::warning(format!(
            "Подтвердите отключение: {} — нажмите «Подтвердить отключение» ещё раз. Будут удалены только его локальные данные и сохранённый доступ; события в Google не изменятся.",
            google_account_numbered_label(index, account)
        )))
    }

    fn google_request_disconnect(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
    ) -> Notice {
        let (account, _) = match self.actionable_google_account(view) {
            Ok(value) => value,
            Err(notice) => return self.set_notice(notice),
        };
        let key = account.account.clone();
        let session = account.calendar_session();
        match commands.google_disconnect(session) {
            Ok(()) => {
                self.google.pending_disconnect = Some(key);
                self.set_notice(Notice::info(
                    "Удаление локальных данных Google-аккаунта запрошено. Подтверждение появится после записи.",
                ))
            }
            Err(rejected) => self.set_notice(Notice::error(rejection_text(rejected))),
        }
    }

    fn google_retry_disconnect(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
    ) -> Notice {
        let Some(account) = self.selected_google_account(view) else {
            return self.set_notice(Notice::warning("Сначала выберите Google-аккаунт в списке."));
        };
        if !account.deleting {
            return self.set_notice(Notice::warning(
                "У этого Google-аккаунта нет незавершённого удаления.",
            ));
        }
        let key = account.account.clone();
        match commands.google_retry_disconnect(account.calendar_session()) {
            Ok(()) => {
                self.google.pending_disconnect = Some(key);
                self.set_notice(Notice::info(
                    "Повтор удаления Google-аккаунта запрошен. Подтверждение появится после записи.",
                ))
            }
            Err(rejected) => self.set_notice(Notice::error(rejection_text(rejected))),
        }
    }

    // ---- T-007 Google sign-in: own attempt + window generation -------------

    /// Start a new-account Google sign-in from this window generation. The
    /// returned handle's attempt is remembered with that generation; only its
    /// own outcome can ever become a receipt in this dialog.
    pub fn google_login_start(
        &mut self,
        commands: &dyn CalendarCommands,
        generation: u64,
    ) -> Notice {
        self.confirm_disconnect = None;
        self.google.confirm_disconnect = None;
        self.start_google_login_attempt(commands, generation, None)
    }

    /// Reauthorize the selected live Google account by its CalendarSession.
    /// The coordinator targets the verified sub, so a repeat never duplicates.
    pub fn google_reauth_start(
        &mut self,
        commands: &dyn CalendarCommands,
        view: &CalendarView,
        generation: u64,
    ) -> Notice {
        self.confirm_disconnect = None;
        self.google.confirm_disconnect = None;
        let Some(account) = self.selected_google_account(view) else {
            let notice = Notice::warning(
                "Сначала выберите Google-аккаунт в списке: повторный вход относится к его сеансу.",
            );
            return self.google_hint_notice(notice);
        };
        if account.deleting {
            return self.google_hint_notice(Notice::warning("Google-аккаунт уже удаляется."));
        }
        let session = account.calendar_session();
        self.start_google_login_attempt(commands, generation, Some(session))
    }

    fn start_google_login_attempt(
        &mut self,
        commands: &dyn CalendarCommands,
        generation: u64,
        session: Option<CalendarSession>,
    ) -> Notice {
        // google_login_view() is updated synchronously by the attempt start;
        // a second click must never replace the attempt we already watch.
        if commands.google_login_view().in_progress {
            let notice = Notice::warning(
                "Вход Google уже выполняется — дождитесь завершения или нажмите «Отменить вход».",
            );
            return self.google_hint_notice(notice);
        }
        let reauth = session.is_some();
        let started = match session {
            Some(session) => commands.google_reauth_start(session),
            None => commands.google_login_start(),
        };
        match started {
            Ok(handle) => {
                let attempt = handle.attempt();
                self.google.login_watch = Some(GoogleLoginWatch {
                    attempt,
                    generation,
                    handle,
                });
                // The handle exists before the OAuth worker has started. Do
                // not promise a browser here: an absent Desktop JSON refuses
                // the attempt before any browser launch; progress/result text
                // appears in the header hint from the coordinator's own view.
                self.google_hint = None;
                self.set_notice(Notice::info(if reauth {
                    "Повторный вход Google запускается. Для отмены нажмите «Отменить вход»."
                } else {
                    "Вход Google запускается. Для отмены нажмите «Отменить вход»."
                }))
            }
            Err(error) => {
                let notice = Notice::error(google_login_start_error_text(error));
                self.google_hint_notice(notice)
            }
        }
    }

    /// Cancel the attempt this dialog (and this exact window generation)
    /// started. The handle's synchronous cancel is authoritative: false means
    /// the token write has already begun, so no cancellation is claimed.
    pub fn google_cancel_login_click(&mut self, generation: u64) -> Notice {
        let accepted = {
            let Some(watch) = self.google.login_watch.as_ref() else {
                let notice = Notice::warning(
                    "Вход Google из этого окна не запускался.",
                );
                return self.google_hint_notice(notice);
            };
            if watch.generation != generation {
                let notice = Notice::warning(
                    "Вход Google запущен другим окном — отмена не отправлена.",
                );
                return self.google_hint_notice(notice);
            }
            watch.handle.cancel()
        };
        if accepted {
            self.google.login_watch = None;
            self.google_hint_notice(Notice::info("Вход Google отменён."))
        } else {
            // Keep the watch: the committing attempt will publish its own
            // success or error receipt, and cancel() may not lie about it.
            let notice = Notice::warning(
                "Вход уже завершается: доступ записывается, отмена не принята. Дождитесь результата.",
            );
            self.google_hint_notice(notice)
        }
    }

    /// Cancel only the sign-in started by this exact window generation. Called
    /// when the dialog closes (including owner shutdown). No notice is stored
    /// for a window that is going away: late outcomes stay silent.
    pub fn google_login_closed(&mut self, generation: u64) -> bool {
        let Some(watch) = self.google.login_watch.as_ref() else {
            return false;
        };
        if watch.generation != generation {
            return false;
        }
        let watch = self.google.login_watch.take().expect("checked watch");
        watch.handle.cancel()
    }

    /// True only for the sign-in this exact window generation started and
    /// still watches. Both the 250 ms timer and intermediate progress use this.
    pub fn google_login_watch_active_for(&self, generation: u64) -> bool {
        self.google
            .login_watch
            .as_ref()
            .is_some_and(|watch| watch.generation == generation)
    }

    /// Intermediate progress only for this dialog's own active watch and its
    /// exact attempt. Foreign attempts, old terminal outcomes and reopened
    /// dialogs produce None; the terminal notice is observe_google_login's job.
    pub fn google_login_progress_text(
        &self,
        generation: u64,
        login: &GoogleLoginView,
    ) -> Option<String> {
        let watch = self.google.login_watch.as_ref()?;
        if watch.generation != generation {
            return None;
        }
        google_login_progress_text(login, Some(watch.attempt))
    }

    /// The short line shown in the EXISTING Google setup hint next to the
    /// sign-in buttons. Priority: a Google login/setup result explicitly
    /// recorded by those paths; then an own live login progress; then the
    /// static setup instruction. Generic notices of other actions are never
    /// consulted here, so no foreign message is mixed into this hint.
    pub fn google_setup_hint_text(&self, generation: u64, login: &GoogleLoginView) -> String {
        if let Some(hint) = &self.google_hint {
            return hint.clone();
        }
        if let Some(progress) = self.google_login_progress_text(generation, login) {
            return progress;
        }
        GOOGLE_SETUP_HINT.to_owned()
    }

    /// Consume the coordinator's secret-free login status. Only this dialog's
    /// own attempt (and only its exact window generation) can produce a
    /// notice. Another attempt's outcome is never mistaken for ours.
    pub fn observe_google_login(
        &mut self,
        generation: u64,
        login: &GoogleLoginView,
    ) -> Option<Notice> {
        let Some(watch) = self.google.login_watch.as_ref() else {
            return None;
        };
        if watch.generation != generation {
            return None;
        }
        let attempt = watch.attempt;
        if login.attempt != attempt {
            self.google.login_watch = None;
            let notice = Notice::warning(
                "Вход Google больше не активен в этом окне — состояние обновлено, повторите вход при необходимости.",
            );
            self.set_notice_for(CalendarPage::Google, notice.clone());
            self.google_hint =
                Some("Вход Google больше не активен — повторите вход.".to_owned());
            return Some(notice);
        }
        if login.in_progress {
            return None;
        }
        match login.outcome.clone() {
            Some(Ok(account)) => {
                self.google.login_watch = None;
                if self.google.selected_account.as_ref() != Some(&account) {
                    self.google.selected_account = Some(account);
                    self.google.selected_calendar = None;
                }
                self.google.confirm_disconnect = None;
                let notice = Notice::success(
                    "Вход Google завершён: доступ сохранён. Google-аккаунт выбран.",
                );
                self.set_notice_for(CalendarPage::Google, notice.clone());
                self.google_hint =
                    Some("Вход Google завершён: доступ сохранён.".to_owned());
                Some(notice)
            }
            Some(Err(GoogleLoginError::Cancelled)) => {
                self.google.login_watch = None;
                let notice = Notice::info("Вход Google отменён.");
                self.set_notice_for(CalendarPage::Google, notice.clone());
                self.google_hint = Some("Вход Google отменён.".to_owned());
                Some(notice)
            }
            Some(Err(error)) => {
                self.google.login_watch = None;
                let notice = Notice::error(format!(
                    "Вход Google не завершён: {}.",
                    describe_google_login_error(&error)
                ));
                self.set_notice_for(CalendarPage::Google, notice.clone());
                self.google_hint = Some(google_login_hint_error(&error));
                Some(notice)
            }
            None => None,
        }
    }

    // ---- T-009 appearance draft / atomic save ------------------------------

    fn ensure_appearance_draft(&mut self, view: &CalendarView) {
        if self.appearance_draft.is_none() {
            self.appearance_draft = Some(CalendarAppearanceDraft::from_view(view));
        }
    }

    /// The selected calendar's draft row in this exact view identity.
    pub fn selected_draft_row<'a>(&'a self, view: &CalendarView) -> Option<&'a AppearanceCollectionDraft> {
        let draft = self.appearance_draft.as_ref()?;
        let profile = self.selected_profile(view)?;
        let collection = self.selected_collection(view)?;
        draft.row(profile, collection)
    }

    fn selected_draft_row_mut(&mut self, view: &CalendarView) -> Option<&mut AppearanceCollectionDraft> {
        let (key, principal, href) = {
            let profile = self.selected_profile(view)?;
            let collection = self.selected_collection(view)?;
            (profile.key.clone(), profile.principal.clone(), collection.href.clone())
        };
        self.appearance_draft.as_mut()?.collections.iter_mut().find(|row| {
            row.key == key && row.principal == principal && row.href == href
        })
    }

    /// The selected Google calendar's draft row, bound to this live session
    /// generation (a reconnect makes it absent until reconcile_with_view).
    pub fn selected_google_draft_row<'a>(
        &'a self,
        view: &CalendarView,
    ) -> Option<&'a GoogleAppearanceDraft> {
        let draft = self.appearance_draft.as_ref()?;
        let (account, calendar) = self.selected_google_calendar(view)?;
        draft.google_row(account, calendar)
    }

    /// Draft visibility/style of whichever provider's calendar is selected.
    /// The UI reads these two values for its checkbox, colour and thickness.
    pub fn selected_draft_style(&self, view: &CalendarView) -> Option<(bool, crate::calendar_sync::CalendarStyle)> {
        // The ACTIVE page decides: both pages may have their own selected
        // calendar at once, and the appearance controls show only that row.
        if self.is_google_page() {
            let row = self.selected_google_draft_row(view)?;
            return Some((row.visible, row.style));
        }
        let row = self.selected_draft_row(view)?;
        Some((row.visible, row.style))
    }

    /// Apply one edit to the selected draft row through the shared
    /// CalendarAppearanceDraft (Yandex row or `google_row_mut` target).
    fn edit_selected_draft(
        &mut self,
        view: &CalendarView,
        edit: impl FnOnce(&mut bool, &mut crate::calendar_sync::CalendarStyle),
    ) -> bool {
        if self.google_owns_selection(view) {
            let Some((account, calendar)) = self.selected_google_calendar(view) else {
                return false;
            };
            let Some(draft) = self.appearance_draft.as_mut() else {
                return false;
            };
            // The shared draft owns the live-session lookup: a stale
            // generation returns None and the edit is never redirected.
            let Some(row) = draft.google_row_mut(account, calendar) else {
                return false;
            };
            edit(&mut row.visible, &mut row.style);
            true
        } else {
            let Some(row) = self.selected_draft_row_mut(view) else {
                return false;
            };
            edit(&mut row.visible, &mut row.style);
            true
        }
    }

    fn appearance_pending_warning(&mut self) -> Option<Notice> {
        if self.appearance_pending.is_some() {
            Some(self.set_notice(Notice::warning(
                "Сохранение оформления ещё не подтверждено записью; дождитесь ответа.",
            )))
        } else {
            None
        }
    }

    /// Shared gap, 0..=8; works without any account (the view always has this
    /// global value). The value changes the dialog draft only, never the view.
    pub fn set_draft_gap(&mut self, view: &CalendarView, gap: u8) -> Notice {
        if let Some(notice) = self.appearance_pending_warning() {
            return notice;
        }
        if gap > MAX_RING_GAP {
            return self.set_notice(Notice::warning(format!(
                "Зазор должен быть целым числом от 0 до {MAX_RING_GAP}."
            )));
        }
        self.ensure_appearance_draft(view);
        if let Some(draft) = self.appearance_draft.as_mut() {
            draft.appearance.gap = gap;
        }
        self.set_notice(Notice::info(format!(
            "Черновик: общий зазор {gap}. Нажмите «Предпросмотр» или «Сохранить оформление»."
        )))
    }

    /// Shared weekday placement, Inside or Outside, without any account.
    pub fn set_draft_weekdays(&mut self, view: &CalendarView, weekdays: WeekdaysPlacement) -> Notice {
        if let Some(notice) = self.appearance_pending_warning() {
            return notice;
        }
        self.ensure_appearance_draft(view);
        if let Some(draft) = self.appearance_draft.as_mut() {
            draft.appearance.weekdays = weekdays;
        }
        self.set_notice(Notice::info(match weekdays {
            WeekdaysPlacement::Inside => "Черновик: дни недели внутри.",
            WeekdaysPlacement::Outside => "Черновик: дни недели снаружи.",
        }))
    }

    /// Visibility is separate from the subscription: this changes only the
    /// selected calendar's draft display flag (saved atomically later).
    pub fn set_draft_visibility(&mut self, view: &CalendarView, visible: bool) -> Notice {
        if let Some(notice) = self.appearance_pending_warning() {
            return notice;
        }
        self.ensure_appearance_draft(view);
        if !self.edit_selected_draft(view, |row_visible, _| *row_visible = visible) {
            return self.set_notice(Notice::warning("Сначала выберите календарь в списке."));
        }
        self.set_notice(Notice::info(if visible {
            "Черновик: выбранный календарь показывается на часах. Подписка не изменена — сохраните оформление."
        } else {
            "Черновик: выбранный календарь скрыт на часах. Подписка не изменена — сохраните оформление."
        }))
    }

    /// Per-calendar colour (already validated RGB).
    pub fn set_draft_color(&mut self, view: &CalendarView, color: [u8; 3]) -> Notice {
        if let Some(notice) = self.appearance_pending_warning() {
            return notice;
        }
        self.ensure_appearance_draft(view);
        if !self.edit_selected_draft(view, |_, style| style.color = color) {
            return self.set_notice(Notice::warning("Сначала выберите календарь в списке."));
        }
        self.set_notice(Notice::info("Черновик: цвет выбранного календаря изменён."))
    }

    /// Per-calendar thickness, 1..=16. Values are validated, never clamped.
    pub fn set_draft_thickness(&mut self, view: &CalendarView, thickness: u8) -> Notice {
        if let Some(notice) = self.appearance_pending_warning() {
            return notice;
        }
        if !(MIN_CALENDAR_THICKNESS..=MAX_CALENDAR_THICKNESS).contains(&thickness) {
            return self.set_notice(Notice::warning(format!(
                "Толщина должна быть целым числом от {MIN_CALENDAR_THICKNESS} до {MAX_CALENDAR_THICKNESS}."
            )));
        }
        self.ensure_appearance_draft(view);
        if !self.edit_selected_draft(view, |_, style| style.thickness = thickness) {
            return self.set_notice(Notice::warning("Сначала выберите календарь в списке."));
        }
        self.set_notice(Notice::info(format!(
            "Черновик: толщина выбранного календаря {thickness}."
        )))
    }

    /// The draft differs from the saved values of this exact view.
    #[cfg(test)]
    pub fn appearance_draft_differs(&self, view: &CalendarView) -> bool {
        let Some(draft) = self.appearance_draft.as_ref() else { return false };
        let update = draft.build_update(view);
        update.appearance != view.appearance || !update.has_no_collection_changes()
    }

    /// Queue the ONE atomic appearance update with a fresh process-unique
    /// request id. Queue acceptance is not a save: only the coordinator
    /// receipt carrying this exact id settles pending, success or refusal.
    pub fn save_appearance(&mut self, commands: &dyn CalendarCommands, view: &CalendarView) -> Notice {
        if self.appearance_pending.is_some() {
            return self.set_notice(Notice::warning(
                "Сохранение оформления уже ожидает подтверждения.",
            ));
        }
        self.ensure_appearance_draft(view);
        let Some(draft) = self.appearance_draft.as_ref() else {
            return self.set_notice(Notice::warning("Черновик оформления ещё не готов."));
        };
        let mut update = draft.build_update(view);
        if update.appearance == view.appearance && update.has_no_collection_changes() {
            return self.set_notice(Notice::info("Оформление не изменено — сохранять нечего."));
        }
        update.request = next_appearance_request();
        match commands.set_appearance(update.clone()) {
            Ok(()) => {
                self.appearance_pending = Some(update);
                self.set_notice(Notice::info(
                    "Сохранение оформления запрошено. Подтверждение появится после записи.",
                ))
            }
            Err(rejected) => self.set_notice(Notice::error(rejection_text(rejected))),
        }
    }
}

// ---- the one modeless Win32 window -----------------------------------------

/// Main-window → dialog notification: pointer-free, carried after the main
/// window handled WM_CALENDAR_VIEW_CHANGED (and after its own refresh).
pub const WM_CALENDAR_DIALOG_REFRESH: u32 = 0x8000 + 0x108;

const DIALOG_CLASS: &str = "WClockCalendarDialog";
const DIALOG_TITLE: &str = "W-Clock — Календари";
const DIALOG_WIDTH_DIP: i32 = 900;
const DIALOG_HEIGHT_DIP: i32 = 900;
const DIALOG_MIN_WIDTH_DIP: i32 = 760;
const DIALOG_MIN_HEIGHT_DIP: i32 = 660;

const ID_LOGIN: usize = 2001;
const ID_PASSWORD: usize = 2002;
const ID_CONNECT: usize = 2003;
const ID_ACCOUNTS: usize = 2004;
const ID_CALENDARS: usize = 2005;
const ID_SUBSCRIBE: usize = 2006;
const ID_PAUSE: usize = 2007;
const ID_INTERVAL: usize = 2008;
const ID_INTERVAL_APPLY: usize = 2009;
const ID_REFRESH: usize = 2010;
const ID_RETRY: usize = 2011;
const ID_DISCONNECT: usize = 2012;
const ID_RETRY_DELETE: usize = 2013;
const ID_VISIBLE: usize = 2014;
const ID_COLOR: usize = 2015;
const ID_THICKNESS_DEC: usize = 2016;
const ID_GAP_DEC: usize = 2017;
const ID_DAYS_INSIDE: usize = 2018;
const ID_DAYS_OUTSIDE: usize = 2019;
const ID_PREVIEW_APPEARANCE: usize = 2020;
const ID_APPLY_APPEARANCE: usize = 2021;
const ID_THICKNESS_INC: usize = 2022;
const ID_GAP_INC: usize = 2023;
const ID_GOOGLE_LOGIN: usize = 2024;
const ID_GOOGLE_REAUTH: usize = 2025;
const ID_GOOGLE_CANCEL_LOGIN: usize = 2026;
const ID_PAGE_YANDEX: usize = 2027;
const ID_PAGE_GOOGLE: usize = 2028;
// The ONLY command that opens the system file picker for the Google Desktop
// JSON. It lives on the Google page and is guarded in on_click like the other
// page-only commands.
const ID_GOOGLE_SETUP: usize = 2029;
const IDCANCEL: usize = 2;

/// While the vault/transport startup is unresolved the worker in window.rs
/// stores a failure without a view notification, so the dialog polls briefly.
const TIMER_STARTUP_POLL: usize = 0x7A01;
const STARTUP_POLL_MS: u32 = 250;
/// The Google sign-in receipt lives beside the immutable view; its in-flight
/// status is also polled briefly so a lost/missing notification cannot freeze it.
const TIMER_GOOGLE_LOGIN_POLL: usize = 0x7A02;
const GOOGLE_LOGIN_POLL_MS: u32 = 250;

const SS_LEFT: u32 = 0x0000;
const SS_NOPREFIX: u32 = 0x0080;
const ES_PASSWORD: u32 = 0x0020;
const ES_AUTOHSCROLL: u32 = 0x0080;
const ES_MULTILINE: u32 = 0x0004;
const ES_AUTOVSCROLL: u32 = 0x0040;
const ES_READONLY: u32 = 0x0800;
const BK_TRANSPARENT: i32 = 1;

use windows_sys::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, RECT,
    WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, GetMonitorInfoW, GetSysColorBrush, MonitorFromWindow, SetBkMode,
    COLOR_BTNFACE, HDC, HFONT, MONITOR_DEFAULTTONEAREST, MONITORINFO,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{SetScrollInfo, ShowScrollBar, BST_CHECKED};
use windows_sys::Win32::UI::Controls::Dialogs::{
    ChooseColorW, CommDlgExtendedError, GetOpenFileNameW, CHOOSECOLORW, CC_FULLOPEN, CC_RGBINIT,
    OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_ESCAPE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, IsDialogMessageW, IsIconic, IsWindow,
    LoadCursorW, PostMessageW, RegisterClassExW, SendMessageW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, BM_GETCHECK,
    BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, BS_DEFPUSHBUTTON,
    BS_PUSHBUTTON, CREATESTRUCTW,
    CS_HREDRAW, CS_VREDRAW, EN_CHANGE, GWL_STYLE, GWLP_USERDATA, IDC_ARROW, LB_ADDSTRING,
    LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, LB_SETHORIZONTALEXTENT, LBN_SELCHANGE,
    LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, MINMAXINFO, MSG, SM_CXSCREEN,
    SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOW, WM_COMMAND, WM_CREATE,
    WM_CLOSE, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED, WM_GETMINMAXINFO, WM_KEYDOWN, WM_NCCREATE,
    WM_NCDESTROY, WM_SETFONT, WM_SIZE, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_CONTROLPARENT, WS_EX_DLGMODALFRAME, WS_HSCROLL, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP,
    WS_GROUP, WS_SYSMENU, WS_TABSTOP, WS_THICKFRAME, WS_VISIBLE, WS_VSCROLL,
};

use windows_sys::Win32::UI::WindowsAndMessaging::{
    KillTimer, SetTimer, LB_GETCOUNT, LB_GETTOPINDEX, LB_SETTOPINDEX, SB_BOTTOM, SB_LINEUP,
    SB_LINEDOWN, SB_PAGEUP, SB_PAGEDOWN, SB_TOP, SB_THUMBPOSITION, SB_THUMBTRACK, SB_VERT,
    SCROLLINFO, SIF_PAGE, SIF_POS, SIF_RANGE, WM_MOUSEWHEEL, WM_TIMER, WM_VSCROLL,
};

/// What the dialog needs from the main window: the coordinator handle (or
/// nothing during startup) and the two explanatory texts that are not part of
/// the immutable CalendarView. Cloned on every refresh; no lock is held.
#[derive(Default)]
pub struct DialogSource {
    pub coordinator: Option<Arc<CalendarCoordinator>>,
    pub startup_error: Option<String>,
    pub zone_reason: Option<String>,
}

thread_local! {
    /// The one open dialog HWND on the UI thread (null when closed). The
    /// Dialog object itself lives in GWLP_USERDATA and is freed in
    /// WM_NCDESTROY after the window is gone.
    static OPEN_DIALOG: Cell<HWND> = Cell::new(null_mut());
    /// Unique generation of that open dialog instance. A nested Win32 dialog
    /// loop can destroy this dialog and let a new window reuse fields; the
    /// generation is checked before any old pointer is dereferenced again.
    static OPEN_DIALOG_GENERATION: Cell<u64> = Cell::new(0);
}

/// Source of process-unique dialog generations (never a clock value).
static NEXT_DIALOG_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_dialog_generation() -> u64 {
    NEXT_DIALOG_GENERATION.fetch_add(1, Ordering::Relaxed).max(1)
}

/// True only for the same, still-live dialog instance on this UI thread.
unsafe fn dialog_is_current(hwnd: HWND, generation: u64) -> bool {
    !hwnd.is_null()
        && OPEN_DIALOG.with(|cell| cell.get()) == hwnd
        && OPEN_DIALOG_GENERATION.with(|cell| cell.get()) == generation
        && IsWindow(hwnd) != 0
}

/// A listbox row identity for the one account list: a Yandex ProfileKey or a
/// Google stable key. Never an index and never a display label.
#[derive(Clone, PartialEq, Eq)]
enum AccountRowKey {
    Yandex(ProfileKey),
    Google(GoogleAccountKey),
}

/// A calendar listbox row identity for the selected account's provider.
#[derive(Clone, PartialEq, Eq)]
enum CalendarRowKey {
    Yandex(Url),
    Google(GoogleCalendarId),
}

/// Which account owns the interval edit (typed input survives view ticks).
#[derive(Clone, PartialEq, Eq)]
enum IntervalOwner {
    Yandex(ProfileKey),
    Google(GoogleAccountKey),
}

#[derive(Clone, Copy)]
struct Controls {
    tab_yandex: HWND,
    tab_google: HWND,
    intro: HWND,
    login_label: HWND,
    login_edit: HWND,
    password_label: HWND,
    password_edit: HWND,
    password_hint: HWND,
    connect: HWND,
    google_login: HWND,
    google_reauth: HWND,
    google_cancel_login: HWND,
    google_setup: HWND,
    google_setup_hint: HWND,
    accounts_label: HWND,
    accounts: HWND,
    account_info: HWND,
    pause: HWND,
    interval_label: HWND,
    interval_edit: HWND,
    interval_apply: HWND,
    refresh: HWND,
    retry: HWND,
    disconnect: HWND,
    retry_delete: HWND,
    calendars_label: HWND,
    calendars: HWND,
    subscribe: HWND,
    calendar_hint: HWND,
    appearance_label: HWND,
    gap_label: HWND,
    gap_minus: HWND,
    gap_value: HWND,
    gap_plus: HWND,
    days_label: HWND,
    days_inside: HWND,
    days_outside: HWND,
    visibility: HWND,
    appearance_hint: HWND,
    color: HWND,
    thickness_label: HWND,
    thickness_minus: HWND,
    thickness_value: HWND,
    thickness_plus: HWND,
    preview_appearance: HWND,
    apply_appearance: HWND,
    cancel_dialog: HWND,
    zone_label: HWND,
    notice: HWND,
}

impl Controls {
    fn empty() -> Self {
        Self {
            tab_yandex: null_mut(),
            tab_google: null_mut(),
            intro: null_mut(),
            login_label: null_mut(),
            login_edit: null_mut(),
            password_label: null_mut(),
            password_edit: null_mut(),
            password_hint: null_mut(),
            connect: null_mut(),
            google_login: null_mut(),
            google_reauth: null_mut(),
            google_cancel_login: null_mut(),
            google_setup: null_mut(),
            google_setup_hint: null_mut(),
            accounts_label: null_mut(),
            accounts: null_mut(),
            account_info: null_mut(),
            pause: null_mut(),
            interval_label: null_mut(),
            interval_edit: null_mut(),
            interval_apply: null_mut(),
            refresh: null_mut(),
            retry: null_mut(),
            disconnect: null_mut(),
            retry_delete: null_mut(),
            calendars_label: null_mut(),
            calendars: null_mut(),
            subscribe: null_mut(),
            calendar_hint: null_mut(),
            appearance_label: null_mut(),
            gap_label: null_mut(),
            gap_minus: null_mut(),
            gap_value: null_mut(),
            gap_plus: null_mut(),
            days_label: null_mut(),
            days_inside: null_mut(),
            days_outside: null_mut(),
            visibility: null_mut(),
            appearance_hint: null_mut(),
            color: null_mut(),
            thickness_label: null_mut(),
            thickness_minus: null_mut(),
            thickness_value: null_mut(),
            thickness_plus: null_mut(),
            preview_appearance: null_mut(),
            apply_appearance: null_mut(),
            cancel_dialog: null_mut(),
            zone_label: null_mut(),
            notice: null_mut(),
        }
    }

    fn all(&self) -> Vec<HWND> {
        vec![
            self.tab_yandex,
            self.tab_google,
            self.intro,
            self.login_label,
            self.login_edit,
            self.password_label,
            self.password_edit,
            self.password_hint,
            self.connect,
            self.google_login,
            self.google_reauth,
            self.google_cancel_login,
            self.google_setup,
            self.google_setup_hint,
            self.accounts_label,
            self.accounts,
            self.account_info,
            self.pause,
            self.interval_label,
            self.interval_edit,
            self.interval_apply,
            self.refresh,
            self.retry,
            self.disconnect,
            self.retry_delete,
            self.calendars_label,
            self.calendars,
            self.subscribe,
            self.calendar_hint,
            self.appearance_label,
            self.gap_label,
            self.gap_minus,
            self.gap_value,
            self.gap_plus,
            self.days_label,
            self.days_inside,
            self.days_outside,
            self.visibility,
            self.appearance_hint,
            self.color,
            self.thickness_label,
            self.thickness_minus,
            self.thickness_value,
            self.thickness_plus,
            self.preview_appearance,
            self.apply_appearance,
            self.cancel_dialog,
            self.zone_label,
            self.notice,
        ]
    }
}

/// Heap-owned dialog state. The window holds only its pointer in USERDATA.
struct Dialog {
    hwnd: HWND,
    /// Process-unique generation of this dialog instance; checked after any
    /// nested Win32 loop before touching the pointer again.
    generation: u64,
    /// Owner (the main clock window), used for preview/cancel and the colour
    /// chooser; never modified here.
    owner: HWND,
    hinstance: HINSTANCE,
    controls: Controls,
    state: DialogState,
    dpi: u32,
    font: HFONT,
    /// False until CreateWindowExW returned: WM_NCDESTROY frees the box only
    /// after that (the failed-create path is cleaned by open()).
    armed: bool,
    creation_error: Option<String>,
    /// Index ↔ identity maps rebuilt for the exact view that produced the rows.
    account_keys: Vec<AccountRowKey>,
    calendar_keys: Vec<CalendarRowKey>,
    /// Which account's interval is currently in the edit, and whether the
    /// user typed into it. A view tick never overwrites typed input.
    interval_for: Option<IntervalOwner>,
    interval_dirty: bool,
    /// True while programmatic SetWindowTextW runs: its EN_CHANGE is ours.
    syncing: bool,
    /// Vertical scroll of the whole dialog when the client is shorter than
    /// the readable minimum (small work area / high DPI).
    scroll_pos: i32,
    max_scroll: i32,
    scrollbar_shown: bool,
    /// Last rows put into each listbox: an identical rebuild is skipped so
    /// the listbox (and therefore its scroll position) stays untouched.
    account_rows: Vec<String>,
    calendar_rows: Vec<String>,
    /// Native system colour chooser custom palette (dialog-local only).
    custom_colors: [COLORREF; 16],
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn scale_dip(dip: i32, dpi: u32) -> i32 {
    let dpi = i64::from(dpi.max(1));
    ((i64::from(dip) * dpi + 48) / 96) as i32
}

fn dialog_ptr(hwnd: HWND) -> *mut Dialog {
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Dialog }
}

fn make_font(dpi: u32) -> HFONT {
    let face = wide("Segoe UI");
    let height = -(((dpi as i32) * 10 + 36) / 72);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            face.as_ptr(),
        )
    }
}

/// Read a control's text (UTF-16 → String) with a bounded allocation.
unsafe fn window_text(control: HWND) -> String {
    if control.is_null() {
        return String::new();
    }
    let len = GetWindowTextLengthW(control);
    if len <= 0 {
        return String::new();
    }
    let mut buffer = vec![0u16; len as usize + 1];
    let got = GetWindowTextW(control, buffer.as_mut_ptr(), buffer.len() as i32);
    if got <= 0 {
        return String::new();
    }
    buffer.truncate(got as usize);
    String::from_utf16_lossy(&buffer)
}

unsafe fn set_text(control: HWND, text: &str) {
    if control.is_null() {
        return;
    }
    let text_w = wide(text);
    SetWindowTextW(control, text_w.as_ptr());
}

/// A read-only multiline EDIT expects CRLF line separators.
unsafe fn set_multiline_text(control: HWND, text: &str) {
    let converted = text.replace('\n', "\r\n");
    set_text(control, &converted);
}

/// Create every child control once. Nothing here reads or writes the model.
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
            id as *mut std::ffi::c_void,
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

    let label_style = SS_LEFT | SS_NOPREFIX;
    let button_style = WS_TABSTOP | (BS_PUSHBUTTON as u32);
    let default_button_style = WS_TABSTOP | (BS_DEFPUSHBUTTON as u32);
    let edit_style = WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL;
    let password_style = WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL | ES_PASSWORD;
    let info_style = WS_TABSTOP
        | WS_VSCROLL
        | WS_BORDER
        | ES_MULTILINE
        | ES_AUTOVSCROLL
        | ES_READONLY;
    let list_style = WS_TABSTOP
        | WS_VSCROLL
        | WS_HSCROLL
        | WS_BORDER
        | (LBS_NOTIFY as u32)
        | (LBS_NOINTEGRALHEIGHT as u32);

    // The permanent tab switch: two radio-style buttons in their own WS_GROUP.
    // They exist for the whole lifetime of the window (never recreated by a
    // view refresh), so the active page is always one Tab / arrow away.
    (*d).controls.tab_yandex = make(
        "BUTTON",
        CalendarPage::Yandex.title(),
        WS_TABSTOP | WS_GROUP | (BS_AUTORADIOBUTTON as u32),
        ID_PAGE_YANDEX,
    )?;
    (*d).controls.tab_google = make(
        "BUTTON",
        CalendarPage::Google.title(),
        WS_TABSTOP | (BS_AUTORADIOBUTTON as u32),
        ID_PAGE_GOOGLE,
    )?;
    // WS_GROUP closes the two-tab radio group: the Yandex login fields and
    // every later control must never become arrow-key members of the tabs.
    (*d).controls.intro = make("STATIC", YANDEX_INTRO, label_style | WS_GROUP, 0)?;
    (*d).controls.login_label = make("STATIC", "Логин (полный адрес):", label_style, 0)?;
    (*d).controls.login_edit = make("EDIT", "", edit_style, ID_LOGIN)?;
    (*d).controls.password_label = make(
        "STATIC",
        "Пароль приложения «Календарь»:",
        label_style,
        0,
    )?;
    (*d).controls.password_edit = make("EDIT", "", password_style, ID_PASSWORD)?;
    (*d).controls.password_hint = make(
        "STATIC",
        "Подсказка: Яндекс ID → Пароли приложений → Календарь → CalDAV. Нужен пароль приложения «Календарь»; основной пароль Яндекса не подходит. Повторный вход с тем же адресом обновляет доступ без второго аккаунта.",
        label_style,
        0,
    )?;
    (*d).controls.connect = make(
        "BUTTON",
        "Подключить / войти снова",
        default_button_style,
        ID_CONNECT,
    )?;
    (*d).controls.google_login = make(
        "BUTTON",
        "Подключить Google…",
        button_style,
        ID_GOOGLE_LOGIN,
    )?;
    (*d).controls.google_reauth = make(
        "BUTTON",
        "Войти в Google снова",
        button_style,
        ID_GOOGLE_REAUTH,
    )?;
    (*d).controls.google_cancel_login = make(
        "BUTTON",
        "Отменить вход",
        button_style,
        ID_GOOGLE_CANCEL_LOGIN,
    )?;
    // The single explicit Google Desktop JSON setup path. It is shown only on
    // the Google page and is enabled/disabled with that page.
    (*d).controls.google_setup_hint = make("STATIC", GOOGLE_SETUP_HINT, label_style, 0)?;
    (*d).controls.google_setup = make(
        "BUTTON",
        GOOGLE_SETUP_LABEL,
        button_style,
        ID_GOOGLE_SETUP,
    )?;
    (*d).controls.accounts_label = make("STATIC", "Аккаунты", label_style, 0)?;
    (*d).controls.accounts = make("LISTBOX", "", list_style, ID_ACCOUNTS)?;
    (*d).controls.account_info = make("EDIT", "", info_style, 0)?;
    (*d).controls.pause = make(
        "BUTTON",
        "Автообновление включено",
        WS_TABSTOP | (BS_AUTOCHECKBOX as u32),
        ID_PAUSE,
    )?;
    (*d).controls.interval_label = make("STATIC", "Интервал, мин:", label_style, 0)?;
    (*d).controls.interval_edit = make("EDIT", "", edit_style, ID_INTERVAL)?;
    (*d).controls.interval_apply = make(
        "BUTTON",
        "Применить интервал",
        button_style,
        ID_INTERVAL_APPLY,
    )?;
    (*d).controls.refresh = make("BUTTON", "Обновить сейчас", button_style, ID_REFRESH)?;
    (*d).controls.retry = make("BUTTON", "Повторить", button_style, ID_RETRY)?;
    (*d).controls.disconnect = make("BUTTON", "Отключить…", button_style, ID_DISCONNECT)?;
    (*d).controls.retry_delete = make(
        "BUTTON",
        "Повторить отключение",
        button_style,
        ID_RETRY_DELETE,
    )?;
    (*d).controls.calendars_label = make("STATIC", "Календари (подписки)", label_style, 0)?;
    (*d).controls.calendars = make("LISTBOX", "", list_style, ID_CALENDARS)?;
    // An explicit command button for the highlighted calendar row: its text
    // changes between "Подключить календарь" and "Отключить календарь".
    // It is not account deletion and not the visibility checkbox below.
    (*d).controls.subscribe = make(
        "BUTTON",
        "Подключить календарь",
        button_style,
        ID_SUBSCRIBE,
    )?;
    (*d).controls.calendar_hint = make("STATIC", CALENDAR_HINT, label_style, 0)?;

    (*d).controls.cancel_dialog = make("BUTTON", "Отмена", button_style, IDCANCEL)?;
    (*d).controls.zone_label = make("STATIC", "", label_style, 0)?;
    (*d).controls.notice = make("EDIT", "", info_style, 0)?;
    Ok(())
}

/// Vertical heights of the three flexible areas at a physical client height.
/// Pure arithmetic used by layout_dialog and unit-tested for the framed
/// 660/700-DIP window sizes and for a small work area (content scrolls).
/// The sum of the returned heights plus the fixed rows ends exactly at the
/// subscribe row's top edge, so the calendars list cannot overlap it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListHeights {
    pub accounts: i32,
    pub info: i32,
    pub calendars: i32,
}

/// Minimum virtual client height in logical pixels. When the real client is
/// lower (small work area or high DPI) the dialog scrolls vertically instead
/// of squeezing or overlapping its rows.
const DIALOG_MIN_CONTENT_HEIGHT_DIP: i32 = 800;
/// One keyboard/wheel line of the dialog scroll, in logical pixels.
const SCROLL_LINE_DIP: i32 = 24;
/// Height of the one-line subscription hint under the calendars list.
const CALENDAR_HINT_DIP: i32 = 32;
/// Height of the Google setup explanation above the explicit JSON button.
const GOOGLE_SETUP_HINT_DIP: i32 = 32;
/// The explicit setup caption and its plain-language instruction. The button
/// is the ONLY way to open the file picker; opening the page or signing in
/// never shows Explorer.
pub const GOOGLE_SETUP_LABEL: &str = "Выбрать JSON клиента…";
pub const GOOGLE_SETUP_HINT: &str = "Один раз выберите JSON OAuth-клиента Desktop из Google Cloud, затем нажмите «Подключить Google…» для входа через браузер.";
/// Exact short header-hint sentence for a login refused because no usable
/// Desktop OAuth client is configured. It names the JSON button instead of
/// the old environment variable requirement.
pub const GOOGLE_CONFIG_REFUSAL_HINT: &str = "Вход не начат. Сначала нажмите „Выбрать JSON клиента…“ — нужен OAuth-клиент Desktop из Google Cloud.";

/// The virtual content height: the client height or the readable minimum.
/// A taller virtual content is reached through the dialog's own scrollbar.
pub fn dialog_content_height(client_h: i32, dpi: u32) -> i32 {
    client_h.max(scale_dip(DIALOG_MIN_CONTENT_HEIGHT_DIP, dpi))
}

/// Fixed vertical space: (A) from the top of the accounts list down to the
/// end of the calendars label (two gaps, the details area's gap, two button
/// rows and the label), and (B) from the client bottom up to the calendars
/// list's bottom edge (margin, notice, zone, appearance block, the calendar
/// hint and the explicit subscription button).
pub fn layout_fixed_height(dpi: u32) -> (i32, i32) {
    let gap = scale_dip(6, dpi);
    let button_h = scale_dip(28, dpi);
    let label_h = scale_dip(20, dpi);
    let margin = scale_dip(12, dpi);
    let notice_h = scale_dip(46, dpi);
    let zone_h = scale_dip(20, dpi);
    let hint_h = scale_dip(CALENDAR_HINT_DIP, dpi);
    let after_accounts_label = 2 * gap + 2 * (button_h + gap) + label_h;
    // From the bottom: notice, zone, appearance block, hint, subscription
    // button. The order of the lower block matches layout_dialog exactly.
    let bottom = gap
        + button_h
        + gap
        + hint_h
        + gap
        + zone_h
        + gap
        + notice_h
        + margin;
    (after_accounts_label, bottom)
}

/// Height of the page's own sign-in form: the Yandex login/password rows and
/// their button, or the Google browser button row plus the explanation and
/// the explicit Desktop JSON setup button.
pub fn page_form_height(page: CalendarPage, dpi: u32) -> i32 {
    let s = |dip: i32| scale_dip(dip, dpi);
    let gap = s(6);
    let button_h = s(28);
    match page {
        CalendarPage::Yandex => s(24) + gap + s(24) + gap + s(36) + button_h + gap,
        CalendarPage::Google => {
            button_h + gap + s(GOOGLE_SETUP_HINT_DIP) + gap + button_h + gap
        }
    }
}

/// Top edge of the account listbox: the permanent tabs, the page intro, the
/// page's own sign-in form and the accounts label.
pub fn layout_accounts_top(page: CalendarPage, dpi: u32) -> i32 {
    let s = |dip: i32| scale_dip(dip, dpi);
    let gap = s(6);
    s(8) + s(28) + gap + s(38) + page_form_height(page, dpi) + s(20)
}

/// Pure vertical allocation for a given physical client height and DPI.
/// The accounts list and the details share the space with the calendars
/// list; each gets at least scale_dip(44) whenever the virtual minimum is
/// in effect (dialog_content_height guarantees that).
pub fn layout_list_heights(page: CalendarPage, client_h: i32, dpi: u32) -> ListHeights {
    let s = |dip: i32| scale_dip(dip, dpi);
    let accounts_label_end = layout_accounts_top(page, dpi);
    let (after_accounts_label, bottom) = layout_fixed_height(dpi);
    let total = dialog_content_height(client_h, dpi)
        - bottom
        - accounts_label_end
        - after_accounts_label;
    let min = s(44);
    let (accounts, info) = if total >= 3 * min {
        let extra = total - 3 * min;
        (min + extra * 30 / 100, min + extra * 25 / 100)
    } else {
        ((total / 3).max(1), (total / 3).max(1))
    };
    ListHeights {
        accounts,
        info,
        calendars: (total - accounts - info).max(1),
    }
}

/// DPI-scaled placement. Fixed rows keep their logical sizes; the accounts
/// list, account details and calendars list share the remaining height via
/// layout_list_heights. If the client is shorter than the readable minimum
/// the virtual content scrolls (WS_VSCROLL / WM_VSCROLL), so the bottom
/// block stays reachable on a small work area or at high DPI.
unsafe fn layout_dialog(hwnd: HWND) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    let c = (*d).controls;
    if c.intro.is_null() || c.notice.is_null() {
        return;
    }
    let mut client: RECT = std::mem::zeroed();
    if GetClientRect(hwnd, &mut client) == 0 {
        return;
    }
    let mut width = client.right - client.left;
    let client_h = client.bottom - client.top;
    if width <= 0 || client_h <= 0 {
        return;
    }
    let dpi = (*d).dpi;
    let height = dialog_content_height(client_h, dpi);
    let need_scroll = height > client_h;
    if need_scroll != (*d).scrollbar_shown {
        ShowScrollBar(hwnd, SB_VERT, need_scroll as i32);
        (*d).scrollbar_shown = need_scroll;
        // Showing/hiding the standard scrollbar changes the client width.
        if GetClientRect(hwnd, &mut client) == 0 {
            return;
        }
        width = client.right - client.left;
    }
    let max_scroll = (height - client_h).max(0);
    (*d).max_scroll = max_scroll;
    let scroll = (*d).scroll_pos.clamp(0, max_scroll);
    (*d).scroll_pos = scroll;
    let mut scroll_info: SCROLLINFO = std::mem::zeroed();
    scroll_info.cbSize = size_of::<SCROLLINFO>() as u32;
    scroll_info.fMask = SIF_RANGE | SIF_PAGE | SIF_POS;
    scroll_info.nMin = 0;
    scroll_info.nMax = height - 1;
    scroll_info.nPage = client_h as u32;
    scroll_info.nPos = scroll;
    SetScrollInfo(hwnd, SB_VERT, &scroll_info, 1);

    let margin = scale_dip(12, dpi);
    let gap = scale_dip(6, dpi);
    let content = (width - 2 * margin).max(1);
    let edit_h = scale_dip(24, dpi);
    let button_h = scale_dip(28, dpi);
    let label_h = scale_dip(20, dpi);

    let place = |control: HWND, x: i32, y: i32, cx: i32, cy: i32| {
        if !control.is_null() {
            unsafe {
                SetWindowPos(
                    control,
                    null_mut(),
                    x,
                    y - scroll,
                    cx.max(1),
                    cy.max(1),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    };

    let page = (*d).state.page;
    let mut y = scale_dip(8, dpi);
    // The permanent two-tab switch: always visible, never part of a page form.
    place(c.tab_yandex, margin, y, scale_dip(110, dpi), button_h);
    place(
        c.tab_google,
        margin + scale_dip(110, dpi) + gap,
        y,
        scale_dip(110, dpi),
        button_h,
    );
    y += button_h + gap;
    place(c.intro, margin, y, content, scale_dip(34, dpi));
    y += scale_dip(38, dpi);
    if page == CalendarPage::Yandex {
        let label_w = scale_dip(220, dpi);
        place(c.login_label, margin, y + scale_dip(3, dpi), label_w, label_h);
        place(c.login_edit, margin + label_w, y, content - label_w, edit_h);
        y += edit_h + gap;
        place(c.password_label, margin, y + scale_dip(3, dpi), label_w, label_h);
        place(c.password_edit, margin + label_w, y, content - label_w, edit_h);
        y += edit_h + gap;
        place(c.password_hint, margin, y, content, scale_dip(32, dpi));
        y += scale_dip(36, dpi);
        place(c.connect, margin, y, scale_dip(210, dpi), button_h);
        y += button_h + gap;
    } else {
        // Google sign-in is its own button group: no Google password field
        // exists. Only Google controls are placed on this page's form.
        let mut gx = margin;
        place(c.google_login, gx, y, scale_dip(150, dpi), button_h);
        gx += scale_dip(150, dpi) + gap;
        place(c.google_reauth, gx, y, scale_dip(160, dpi), button_h);
        gx += scale_dip(160, dpi) + gap;
        place(c.google_cancel_login, gx, y, scale_dip(130, dpi), button_h);
        y += button_h + gap;
        // Explicit Desktop JSON setup: explanation, then its own button. These
        // controls are placed only on the Google page; nothing here is a file
        // dialog entry until the user presses that button.
        place(c.google_setup_hint, margin, y, content, scale_dip(GOOGLE_SETUP_HINT_DIP, dpi));
        y += scale_dip(GOOGLE_SETUP_HINT_DIP, dpi) + gap;
        place(c.google_setup, margin, y, scale_dip(220, dpi), button_h);
        y += button_h + gap;
    }
    place(c.accounts_label, margin, y, content, label_h);
    y += label_h;

    // The flexible rows: accounts list, details, and the calendars list get
    // the remainder by pure arithmetic (never an overlapping max()).
    let heights = layout_list_heights(page, client_h, dpi);
    place(c.accounts, margin, y, content, heights.accounts);
    y += heights.accounts + gap;
    place(c.account_info, margin, y, content, heights.info);
    y += heights.info + gap;

    // Row: auto-update checkbox, interval edit + apply.
    place(c.pause, margin, y, scale_dip(210, dpi), button_h);
    let mut x = margin + scale_dip(210, dpi) + gap;
    place(c.interval_label, x, y + scale_dip(4, dpi), scale_dip(92, dpi), label_h);
    x += scale_dip(92, dpi);
    place(c.interval_edit, x, y, scale_dip(64, dpi), edit_h);
    x += scale_dip(64, dpi) + gap;
    place(c.interval_apply, x, y, scale_dip(160, dpi), button_h);
    y += button_h + gap;

    // Row: manual refresh/retry, disconnect, retry pending deletion.
    x = margin;
    place(c.refresh, x, y, scale_dip(130, dpi), button_h);
    x += scale_dip(130, dpi) + gap;
    place(c.retry, x, y, scale_dip(110, dpi), button_h);
    x += scale_dip(110, dpi) + gap;
    place(c.disconnect, x, y, scale_dip(220, dpi), button_h);
    x += scale_dip(220, dpi) + gap;
    place(c.retry_delete, x, y, scale_dip(200, dpi), button_h);
    y += button_h + gap;

    place(c.calendars_label, margin, y, content, label_h);
    y += label_h;

    let notice_h = scale_dip(46, dpi);
    let zone_h = scale_dip(20, dpi);
    let hint_h = scale_dip(CALENDAR_HINT_DIP, dpi);
    let notice_y = height - margin - notice_h;
    let zone_y = notice_y - gap - zone_h;
    let hint_y = zone_y - gap - hint_h;
    let buttons_y = hint_y - gap - button_h;
    place(c.calendars, margin, y, content, heights.calendars);
    // The explicit «Подключить календарь» / «Отключить календарь» command and
    // the dialog Cancel button share the row directly under the calendars
    // list. The appearance block moved to «Расписания…»; no empty hole stays.
    place(c.subscribe, margin, buttons_y, scale_dip(240, dpi), button_h);
    place(
        c.cancel_dialog,
        margin + scale_dip(240, dpi) + gap,
        buttons_y,
        scale_dip(96, dpi),
        button_h,
    );
    place(c.calendar_hint, margin, hint_y, content, hint_h);
    place(c.zone_label, margin, zone_y, content, zone_h);
    place(c.notice, margin, notice_y, content, notice_h);
}

/// Move the dialog's own vertical scroll and repaint the rows at the new
/// offset. The absolute value (from WM_VSCROLL) wins over delta.
unsafe fn scroll_dialog(hwnd: HWND, delta: i32, absolute: Option<i32>) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    let current = (*d).scroll_pos;
    let target = match absolute {
        Some(value) => value,
        None => current.saturating_add(delta),
    };
    let clamped = target.clamp(0, (*d).max_scroll);
    if clamped != current {
        (*d).scroll_pos = clamped;
        layout_dialog(hwnd);
    }
}

/// Work area of the monitor the window is nearest to (taskbar excluded).
unsafe fn work_area_for(hwnd: HWND) -> Option<RECT> {
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    if monitor.is_null() {
        return None;
    }
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(monitor, &mut info) != 0 {
        Some(info.rcWork)
    } else {
        None
    }
}

/// Centre on the owner's monitor work area; fall back to the primary screen.
unsafe fn placement(owner: HWND, width: i32, height: i32) -> (i32, i32) {
    if !owner.is_null() {
        let monitor = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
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

// ---- view-driven repaint (no borrow survives a control call) --------------

/// True when a listbox rebuild is needed: the row texts OR their identity
/// list changed. When both are equal the control is left untouched, so its
/// scroll position and caret survive every routine view refresh.
fn list_needs_rebuild<T: PartialEq>(
    previous_rows: &[String],
    previous_ids: &[T],
    rows: &[String],
    ids: &[T],
) -> bool {
    previous_rows != rows || previous_ids != ids
}

/// Insert rows one-by-one. Returns only the identities whose LB_ADDSTRING
/// returned its own sequential index. A failure (LB_ERR or a mismatching
/// index) stops the mapping; the caller clears the listbox in that case, so
/// no listbox index can ever point at another account key or calendar href.
fn add_rows_aligned<T: Clone>(
    identities: &[T],
    rows: &[String],
    mut add: impl FnMut(&str) -> isize,
) -> Vec<T> {
    let mut aligned = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let got = add(row);
        if got < 0 || got as usize != index {
            break;
        }
        if let Some(identity) = identities.get(index) {
            aligned.push(identity.clone());
        }
    }
    aligned
}

/// The listbox's top index, saved before LB_SETCURSEL may scroll to the
/// selection, and restored after the rebuild.
unsafe fn list_top_index(list: HWND) -> isize {
    SendMessageW(list, LB_GETTOPINDEX, 0, 0) as isize
}

unsafe fn restore_list_top(list: HWND, top: isize) {
    if top > 0 {
        let count = SendMessageW(list, LB_GETCOUNT, 0, 0) as isize;
        if count > 0 {
            SendMessageW(list, LB_SETTOPINDEX, top.min(count - 1) as usize, 0);
        }
    }
}

/// Rebuild the account listbox from the view. Selection is restored by
/// ProfileKey, never by the previous index; an identical list is not reset.
unsafe fn rebuild_accounts(hwnd: HWND, view: Option<&CalendarView>) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    let list = (*d).controls.accounts;
    if list.is_null() {
        return;
    }
    let mut keys: Vec<AccountRowKey> = Vec::new();
    let mut rows: Vec<String> = Vec::new();
    if let Some(view) = view {
        // One page lists ONLY its own accounts: never a mixed list.
        match (*d).state.page {
            CalendarPage::Yandex => {
                for profile in &view.profiles {
                    keys.push(AccountRowKey::Yandex(profile.key.clone()));
                    rows.push(account_row(profile, view.sampled_at));
                }
            }
            CalendarPage::Google => {
                for (index, account) in view.google_accounts.iter().enumerate() {
                    keys.push(AccountRowKey::Google(account.account.clone()));
                    rows.push(google_account_row(account, index, view.sampled_at));
                }
            }
        }
    }
    let top = list_top_index(list);
    if list_needs_rebuild(&(*d).account_rows, &(*d).account_keys, &rows, &keys) {
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        let aligned = add_rows_aligned(&keys, &rows, |row| {
            let text_w = wide(row);
            SendMessageW(list, LB_ADDSTRING, 0, text_w.as_ptr() as LPARAM) as isize
        });
        if aligned.len() == rows.len() {
            (*d).account_keys = aligned;
            (*d).account_rows = rows;
        } else {
            // The failed list becomes empty together with its key map: an
            // index from the partial listbox can never select a wrong key.
            SendMessageW(list, LB_RESETCONTENT, 0, 0);
            (*d).account_keys.clear();
            (*d).account_rows.clear();
        }
    }
    let selected_key = match (*d).state.page {
        CalendarPage::Yandex => (*d)
            .state
            .selected_account
            .as_ref()
            .map(|key| AccountRowKey::Yandex(key.clone())),
        CalendarPage::Google => (*d)
            .state
            .google
            .selected_account
            .as_ref()
            .map(|key| AccountRowKey::Google(key.clone())),
    };
    let cursor = selected_key
        .and_then(|key| (*d).account_keys.iter().position(|candidate| candidate == &key))
        .unwrap_or(usize::MAX);
    SendMessageW(list, LB_SETCURSEL, cursor, 0);
    restore_list_top(list, top);
    SendMessageW(list, LB_SETHORIZONTALEXTENT, scale_dip(1200, (*d).dpi) as usize, 0);
}

/// Rebuild the collection listbox of the selected account. The heading says
/// "подписки": visibility is edited separately in the appearance block.
unsafe fn rebuild_calendars(hwnd: HWND, view: Option<&CalendarView>) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    let list = (*d).controls.calendars;
    if list.is_null() {
        return;
    }
    let mut keys: Vec<CalendarRowKey> = Vec::new();
    let mut rows: Vec<String> = Vec::new();
    if let Some(view) = view {
        // The active page's own selected account owns this list. The other
        // page may also have a selection; it is never mixed in here.
        match (*d).state.page {
            CalendarPage::Yandex => {
                if let Some(profile) = (*d).state.selected_profile(view) {
                    for collection in &profile.collections {
                        keys.push(CalendarRowKey::Yandex(collection.href.clone()));
                        rows.push(collection_row(collection, view.sampled_at));
                    }
                }
            }
            CalendarPage::Google => {
                if let Some(account) = (*d).state.selected_google_account(view) {
                    for calendar in &account.calendars {
                        keys.push(CalendarRowKey::Google(calendar.calendar_id.clone()));
                        rows.push(google_collection_row(calendar, view.sampled_at));
                    }
                }
            }
        }
    }
    let top = list_top_index(list);
    if list_needs_rebuild(&(*d).calendar_rows, &(*d).calendar_keys, &rows, &keys) {
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        let aligned = add_rows_aligned(&keys, &rows, |row| {
            let row_w = wide(row);
            SendMessageW(list, LB_ADDSTRING, 0, row_w.as_ptr() as LPARAM) as isize
        });
        if aligned.len() == rows.len() {
            (*d).calendar_keys = aligned;
            (*d).calendar_rows = rows;
        } else {
            SendMessageW(list, LB_RESETCONTENT, 0, 0);
            (*d).calendar_keys.clear();
            (*d).calendar_rows.clear();
        }
    }
    let selected_key = match (*d).state.page {
        CalendarPage::Yandex => (*d)
            .state
            .selected_calendar
            .as_ref()
            .map(|href| CalendarRowKey::Yandex(href.clone())),
        CalendarPage::Google => (*d)
            .state
            .google
            .selected_calendar
            .as_ref()
            .map(|id| CalendarRowKey::Google(id.clone())),
    };
    let cursor = selected_key
        .and_then(|key| (*d).calendar_keys.iter().position(|candidate| candidate == &key))
        .unwrap_or(usize::MAX);
    SendMessageW(list, LB_SETCURSEL, cursor, 0);
    restore_list_top(list, top);
    SendMessageW(list, LB_SETHORIZONTALEXTENT, scale_dip(1200, (*d).dpi) as usize, 0);
}

/// Startup text while no coordinator exists yet. None means the dialog has a
/// working coordinator (a view may still be missing for a moment).
pub fn startup_message(source: &DialogSource) -> Option<String> {
    if source.coordinator.is_some() {
        return None;
    }
    Some(match &source.startup_error {
        Some(error) => format!("Календари недоступны: {error}"),
        None => "Календари запускаются…".to_owned(),
    })
}

/// True when startup is no longer pending: a coordinator exists OR the
/// window worker stored its failure (window.rs stores it WITHOUT notifying).
/// The dialog timer polls while this is false, then stops.
pub fn startup_is_settled(source: &DialogSource) -> bool {
    source.coordinator.is_some() || source.startup_error.is_some()
}

/// One startup snapshot: the text and the timer decision are derived from
/// this SAME value. A second read after a no-notify startup failure must not
/// disarm a timer for text that said "запускаются…".
#[derive(Debug, PartialEq, Eq)]
pub struct StartupSnapshot {
    pub message: Option<String>,
    pub settled: bool,
}

impl StartupSnapshot {
    /// True while the 250ms startup poll must stay armed for this snapshot.
    pub fn keeps_timer(&self) -> bool {
        !self.settled
    }
}

/// Build the one snapshot that refresh_view shows and then uses for the timer
/// transition. Pure and unit-tested.
pub fn startup_snapshot(source: &DialogSource) -> StartupSnapshot {
    StartupSnapshot {
        message: startup_message(source),
        settled: startup_is_settled(source),
    }
}

/// Intro of the Yandex page: names the exact fields and the button to press.
pub const YANDEX_INTRO: &str = "Яндекс ID → Пароли приложений → Календарь → CalDAV. Введите полный адрес личного или доменного аккаунта и отдельный пароль приложения «Календарь» — не основной пароль Яндекс ID. Заполните оба поля и нажмите «Подключить / войти снова». Часы только читают события; в Яндексе ничего не изменяется.";
/// Intro of the Google page: the browser is opened only by the explicit button.
pub const GOOGLE_INTRO: &str = "Google Календарь подключается только через системный браузер: нажмите «Подключить Google…» и подтвердите доступ на чтение календарей. Пароль вводится только на сайте Google — здесь полей пароля нет. Повторный вход — «Войти в Google снова». Часы только читают события; в Google ничего не изменяется.";
/// Hint shown directly before the appearance block, under the calendars list.
pub const CALENDAR_HINT: &str = "Выберите календарь в списке и нажмите «Подключить календарь» / «Отключить календарь». Видимость, цвет, ширина, порядок, зазор и дни недели колец — в окне «Расписания…».";
/// T-003: the per-calendar colour and thickness controls moved to the
/// «Расписания…» window. This static hint is shown in their place.
#[allow(dead_code)]
pub const CALENDAR_STYLE_MOVED_HINT: &str =
    "Видимость, цвет, ширина, порядок, зазор и дни недели колец — в «Расписаниях…»";

/// The empty-state summary of one page: never an error, always says what to do.
pub fn page_empty_text(page: CalendarPage, view: &CalendarView) -> String {
    let count = match page {
        CalendarPage::Yandex => view.profiles.len(),
        CalendarPage::Google => view.google_accounts.len(),
    };
    if count == 0 {
        return match page {
            CalendarPage::Yandex => "Аккаунтов Яндекса пока нет. Введите полный адрес и пароль приложения «Календарь» в полях выше и нажмите «Подключить / войти снова» — часы только читают события.".to_owned(),
            CalendarPage::Google => "Google-аккаунтов пока нет. Нажмите «Подключить Google…» выше — вход откроется в системном браузере; пароль вводится только на сайте Google, а часы только читают события.".to_owned(),
        };
    }
    match page {
        CalendarPage::Yandex => "Аккаунт не выбран. Выберите строку в списке аккаунтов выше.".to_owned(),
        CalendarPage::Google => "Google-аккаунт не выбран. Выберите строку в списке аккаунтов выше.".to_owned(),
    }
}

/// Per-provider storage problems: a Google write failure never appears on the
/// Yandex page and a Yandex one never on the Google page. The single global
/// view.notice (a storage-level command message without a provider owner) is
/// shared, because it is not an account status of either provider.
pub fn provider_storage_alert(view: &CalendarView, page: CalendarPage) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    if let Some(notice) = &view.notice {
        lines.push(format!("Сообщение хранилища календарей: {}", notice.text));
    }
    match page {
        CalendarPage::Yandex => {
            for profile in &view.profiles {
                if let Some(failure) = profile.storage_error {
                    lines.push(format!("{}: {}.", profile.login(), describe_storage_failure(failure)));
                }
            }
        }
        CalendarPage::Google => {
            for (index, account) in view.google_accounts.iter().enumerate() {
                if let Some(failure) = account.storage_error {
                    lines.push(format!(
                        "{}: {}.",
                        google_account_numbered_label(index, account),
                        describe_storage_failure(failure)
                    ));
                }
            }
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

/// Show or hide one page-only control. While hidden its WS_TABSTOP is removed
/// as well, and the enable pass disables it: no concealed command can be
/// reached with Tab, an accelerator, or a stray WM_COMMAND. Showing restores
/// the exact original style bits otherwise.
unsafe fn show_page_control(control: HWND, shown: bool, tabstop: bool) {
    if control.is_null() {
        return;
    }
    ShowWindow(control, if shown { SW_SHOW } else { SW_HIDE });
    if tabstop {
        let style = GetWindowLongPtrW(control, GWL_STYLE) as u32;
        let wanted = if shown { style | WS_TABSTOP } else { style & !WS_TABSTOP };
        if wanted != style {
            SetWindowLongPtrW(control, GWL_STYLE, wanted as isize);
        }
    }
}

/// One programmatic state application: the active provider page, checkbox
/// states, enabled buttons, details, zone and notice. It never sends a
/// command and never holds a borrow while a Win32 call can re-enter this
/// window procedure. Only the active page's accounts, calendars, form fields
/// and notices are visible or enabled; the other page keeps its own state.
unsafe fn sync_controls(
    hwnd: HWND,
    source: &DialogSource,
    view: Option<&CalendarView>,
    login: &GoogleLoginView,
) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    let c = (*d).controls;
    if c.notice.is_null() || c.tab_yandex.is_null() {
        return;
    }
    let previous_sync = (*d).syncing;
    (*d).syncing = true;

    let page = (*d).state.page;
    let google_page = page == CalendarPage::Google;

    // The permanent tab switch: pages are exclusive in what they SHOW. The
    // hidden page's form controls are disabled below as well and lose
    // WS_TABSTOP, so IsDialogMessage never reaches a concealed command.
    show_page_control(c.login_label, !google_page, false);
    show_page_control(c.login_edit, !google_page, true);
    show_page_control(c.password_label, !google_page, false);
    show_page_control(c.password_edit, !google_page, true);
    show_page_control(c.password_hint, !google_page, false);
    show_page_control(c.connect, !google_page, true);
    show_page_control(c.google_login, google_page, true);
    show_page_control(c.google_reauth, google_page, true);
    show_page_control(c.google_cancel_login, google_page, true);
    show_page_control(c.google_setup_hint, google_page, false);
    show_page_control(c.google_setup, google_page, true);
    set_text(c.intro, if google_page { GOOGLE_INTRO } else { YANDEX_INTRO });
    if google_page {
        // Dynamic short progress/result in the EXISTING setup hint next to the
        // Google buttons. Its own state is written only by Google login/setup
        // paths; a generic notice of another action is never mixed in here.
        let hint = (*d).state.google_setup_hint_text((*d).generation, login);
        set_text(c.google_setup_hint, &hint);
    }
    set_text(
        c.accounts_label,
        if google_page { "Аккаунты Google" } else { "Аккаунты Яндекса" },
    );
    SendMessageW(
        c.tab_yandex,
        BM_SETCHECK,
        if google_page { 0 } else { BST_CHECKED as WPARAM },
        0,
    );
    SendMessageW(
        c.tab_google,
        BM_SETCHECK,
        if google_page { BST_CHECKED as WPARAM } else { 0 },
        0,
    );

    // One page sees ONLY its own account/calendar selection. Both selections
    // are kept in the state; the other page's one is not shown here.
    let selected = if google_page {
        None
    } else {
        view.and_then(|v| (*d).state.selected_profile(v))
    };
    let selected_google = if google_page {
        view.and_then(|v| (*d).state.selected_google_account(v))
    } else {
        None
    };
    let selected_google_index = if google_page {
        view.and_then(|v| (*d).state.selected_google_index(v))
    } else {
        None
    };
    let has_id = selected.and_then(|p| p.profile).is_some();
    let yandex_deleting = selected.map(|p| p.deleting).unwrap_or(false);
    let google_deleting = selected_google.map(|a| a.deleting).unwrap_or(false);
    let deleting = yandex_deleting || google_deleting;
    let authorized = selected.map(|p| p.authorized).unwrap_or(false);
    let google_active = selected_google
        .map(|account| account.auth_state == GoogleAuthState::Active)
        .unwrap_or(false);
    let selected_collection = if google_page {
        None
    } else {
        view.and_then(|v| (*d).state.selected_collection(v))
    };
    let selected_google_calendar = if google_page {
        view.and_then(|v| (*d).state.selected_google_calendar(v))
            .map(|(_, calendar)| calendar)
    } else {
        None
    };
    let any_account = has_id || selected_google.is_some();
    let editable_account = any_account && !deleting;
    let can_refresh = (has_id && !yandex_deleting && authorized)
        || (selected_google.is_some() && !google_deleting && google_active);
    let row_selected = selected_collection.is_some() || selected_google_calendar.is_some();
    let own_login_watch = (*d).state.google.login_attempt_generation() == Some((*d).generation);
    let google_disconnect_blocked =
        google_page && selected_google.is_some() && own_login_watch;

    let enabled = |value: bool| -> i32 {
        if value {
            1
        } else {
            0
        }
    };
    // Yandex form fields are commands of the Yandex page only.
    EnableWindow(c.login_edit, enabled(!google_page));
    EnableWindow(c.password_edit, enabled(!google_page));
    EnableWindow(c.connect, enabled(!google_page));
    EnableWindow(c.pause, enabled(editable_account));
    EnableWindow(c.interval_edit, enabled(editable_account));
    EnableWindow(c.interval_apply, enabled(editable_account));
    EnableWindow(c.refresh, enabled(can_refresh));
    EnableWindow(c.retry, enabled(can_refresh));
    EnableWindow(c.disconnect, enabled(editable_account && !google_disconnect_blocked));
    EnableWindow(c.retry_delete, enabled(deleting));
    EnableWindow(c.calendars, enabled(editable_account));
    EnableWindow(c.subscribe, enabled(editable_account && row_selected));
    EnableWindow(c.tab_yandex, 1);
    EnableWindow(c.tab_google, 1);
    // Google sign-in is its own button group: no Google password field exists.
    EnableWindow(c.google_login, enabled(google_page && view.is_some() && !login.in_progress));
    EnableWindow(
        c.google_reauth,
        enabled(google_page && selected_google.is_some() && !google_deleting && !login.in_progress),
    );
    EnableWindow(c.google_cancel_login, enabled(google_page && own_login_watch));
    // The explicit Desktop JSON button exists on the Google page only; its
    // hidden state is disabled and has no WS_TABSTOP (show_page_control).
    EnableWindow(c.google_setup, enabled(google_page));

    EnableWindow(c.cancel_dialog, 1);

    // Checkbox "Автообновление включено": checked = not paused.
    let auto = selected
        .map(|p| !p.paused)
        .or_else(|| selected_google.map(|account| !account.paused))
        .unwrap_or(false);
    SendMessageW(
        c.pause,
        BM_SETCHECK,
        if auto { BST_CHECKED as WPARAM } else { 0 },
        0,
    );
    // The subscription button is a plain command: its caption tells the one
    // selected calendar's current state. A checkbox would look like a distant
    // "visibility" switch; this button does NOT delete an account.
    let subscribed = selected_collection
        .map(|collection| collection.selected)
        .or_else(|| selected_google_calendar.map(|calendar| calendar.selected))
        .unwrap_or(false);
    set_text(
        c.subscribe,
        if subscribed { "Отключить календарь" } else { "Подключить календарь" },
    );

    // The first "Отключить…" click arms the confirmation inside the same
    // modeless window; the button then reads "Подтвердить отключение".
    let confirming = selected
        .map(|p| (*d).state.confirm_disconnect.as_ref() == Some(&p.key))
        .unwrap_or(false)
        || selected_google
            .map(|account| {
                (*d).state
                    .google
                    .confirm_disconnect
                    .as_ref()
                    .is_some_and(|confirm| confirm.is_current(&account.calendar_session()))
            })
            .unwrap_or(false);
    set_text(
        c.disconnect,
        if confirming { "Подтвердить отключение" } else { "Отключить…" },
    );

    // Interval field: load on account change; otherwise only refresh it while
    // the user has not typed anything (typed input survives every view tick).
    let selected_key = selected
        .map(|p| IntervalOwner::Yandex(p.key.clone()))
        .or_else(|| {
            selected_google.map(|account| IntervalOwner::Google(account.account.clone()))
        });
    let interval_value = selected
        .map(|p| p.interval_minutes)
        .or_else(|| selected_google.map(|account| account.interval_minutes));
    if (*d).interval_for.as_ref() != selected_key.as_ref() {
        (*d).interval_for = selected_key.clone();
        (*d).interval_dirty = false;
        let text = interval_value.map(|minutes| minutes.to_string()).unwrap_or_default();
        set_text(c.interval_edit, &text);
    } else if !(*d).interval_dirty {
        if let Some(minutes) = interval_value {
            set_text(c.interval_edit, &minutes.to_string());
        }
    }

    // Account summary: only the active page's selected account or its clear
    // empty state; the other page's details are never rendered here.
    let info = match view {
        None => startup_message(source)
            .unwrap_or_else(|| "Сначала выберите аккаунт в списке.".to_owned()),
        Some(v) => {
            if let Some(profile) = selected {
                let mut text = account_details(profile, v.sampled_at);
                if profile.collections.is_empty() && !profile.deleting {
                    text.push('\n');
                    text.push_str("Список календарей пока пуст: нажмите «Обновить сейчас» — список подгрузится, затем выберите строку.");
                }
                text
            } else if let Some(account) = selected_google {
                let mut text = google_account_details(account, selected_google_index.unwrap_or(0), v.sampled_at);
                if account.calendars.is_empty() && !account.deleting {
                    text.push('\n');
                    text.push_str("Список календарей пока пуст: нажмите «Обновить сейчас» — Google вернёт список, затем выберите строку.");
                }
                text
            } else {
                page_empty_text(page, v)
            }
        }
    };
    set_multiline_text(c.account_info, &info);

    // Zone status and the combined notice (local + page storage alert + startup).
    let zone = match view {
        Some(view) => zone_text(view, source.zone_reason.as_deref()),
        None => "Часовой пояс ещё не проверен.".to_owned(),
    };
    set_text(c.zone_label, &zone);

    let mut message = String::new();
    match view {
        Some(view) => {
            if let Some(notice) = (*d).state.notice() {
                message.push_str(&notice.text);
            }
            if let Some(alert) = provider_storage_alert(view, page) {
                if !message.is_empty() {
                    message.push('\n');
                }
                message.push_str(&alert);
            }
        }
        None => {
            if let Some(text) = startup_message(source) {
                message = text;
            }
        }
    }
    // Only OUR active attempt may show an intermediate in-progress line, and
    // only on its Google page. Terminal outcomes are one-shot notices from
    // observe_google_login for that page only; a reopened window or the other
    // page never replays them.
    if google_page {
        if let Some(status) =
            (*d).state
                .google_login_progress_text((*d).generation, login)
        {
            if !message.contains(&status) {
                if !message.is_empty() {
                    message.push('\n');
                }
                message.push_str(&status);
            }
        }
    }
    set_multiline_text(c.notice, &message);

    (*d).syncing = previous_sync;
}

/// Read the current source (never held across a control call) and apply its
/// view: state transitions first, then both lists, then every dependent field.
/// Returns whether the SNAPSHOT ACTUALLY DISPLAYED is settled; the startup
/// timer is armed/killed only from that same snapshot. A worker may store
/// startup_error (without notify) right after this read: the snapshot still
/// says "запускаются…", so the timer stays armed and the next tick shows the
/// error. Re-reading the source for the timer decision would lose it.
unsafe fn refresh_view(hwnd: HWND) -> bool {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return true;
    }
    let source = crate::calendar_dialog_source();
    let view: Option<Arc<CalendarView>> = source.coordinator.as_ref().map(|c| c.view());
    let login = source
        .coordinator
        .as_ref()
        .map(|c| c.google_login_view())
        .unwrap_or_default();
    let was_appearance_previewing = (*d).state.appearance_previewing;
    let generation = (*d).generation;
    if let Some(view) = view.as_deref() {
        // Pure model transitions: no Win32 call happens while this borrow is
        // alive, so a synchronous child notification cannot re-enter it.
        let state = &mut (*d).state;
        let _ = state.observe(view);
        state.ensure_selection(view);
    }
    // google_login_view() is a separate receipt from the immutable view. Only
    // this dialog's attempt at this window generation can settle a notice.
    let _ = (*d).state.observe_google_login(generation, &login);
    // The atomic save became visible (receipt) or the draft rows disappeared:
    // only now drop the main-window preview copy and let the saved view be
    // the frame (no rollback of sync/login state).
    let appearance_just_saved =
        was_appearance_previewing && !(*d).state.appearance_previewing;
    rebuild_accounts(hwnd, view.as_deref());
    rebuild_calendars(hwnd, view.as_deref());
    sync_controls(hwnd, &source, view.as_deref(), &login);
    if appearance_just_saved {
        crate::cancel_calendar_appearance_preview((*d).owner);
    }
    let startup = startup_snapshot(&source);
    if startup.keeps_timer() {
        SetTimer(hwnd, TIMER_STARTUP_POLL, STARTUP_POLL_MS, None);
    } else {
        KillTimer(hwnd, TIMER_STARTUP_POLL);
    }
    // Poll only while this exact window generation has its own active watch
    // (the attempt we started still awaits its receipt). A foreign in-progress
    // attempt or a stale global outcome never arms this timer.
    if (*d).state.google_login_watch_active_for((*d).generation) {
        SetTimer(hwnd, TIMER_GOOGLE_LOGIN_POLL, GOOGLE_LOGIN_POLL_MS, None);
    } else {
        KillTimer(hwnd, TIMER_GOOGLE_LOGIN_POLL);
    }
    startup.settled
}

// ---- commands from the child controls -------------------------------------

unsafe fn on_account_selected(hwnd: HWND) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    let list = (*d).controls.accounts;
    let index = SendMessageW(list, LB_GETCURSEL, 0, 0) as isize;
    if index >= 0 && (index as usize) < (*d).account_keys.len() {
        let key = (&(*d).account_keys)[index as usize].clone();
        // The listbox holds ONLY the active page's accounts. Both pages keep
        // their own selection, so choosing here never clears the other page.
        match ((*d).state.page, key) {
            (CalendarPage::Yandex, AccountRowKey::Yandex(key)) => {
                if (*d).state.selected_account.as_ref() != Some(&key) {
                    (*d).state.selected_account = Some(key);
                    (*d).state.selected_calendar = None;
                    (*d).state.confirm_disconnect = None;
                    (*d).interval_dirty = false;
                }
            }
            (CalendarPage::Google, AccountRowKey::Google(key)) => {
                if (*d).state.google.selected_account.as_ref() != Some(&key) {
                    (*d).state.google.selected_account = Some(key);
                    (*d).state.google.selected_calendar = None;
                    (*d).state.google.confirm_disconnect = None;
                    (*d).interval_dirty = false;
                }
            }
            _ => {}
        }
    }
    refresh_view(hwnd);
}

unsafe fn on_calendar_selected(hwnd: HWND) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    let list = (*d).controls.calendars;
    let index = SendMessageW(list, LB_GETCURSEL, 0, 0) as isize;
    if index >= 0 && (index as usize) < (*d).calendar_keys.len() {
        match ((*d).state.page, (&(*d).calendar_keys)[index as usize].clone()) {
            (CalendarPage::Yandex, CalendarRowKey::Yandex(href)) => {
                (*d).state.selected_calendar = Some(href);
            }
            (CalendarPage::Google, CalendarRowKey::Google(id)) => {
                (*d).state.google.selected_calendar = Some(id);
            }
            _ => {}
        }
    }
    refresh_view(hwnd);
}

/// EN_CHANGE of the interval edit: remember typed text as a draft unless it
/// equals the displayed value, so a view refresh never clobbers the input.
unsafe fn on_interval_edited(hwnd: HWND) {
    let d = dialog_ptr(hwnd);
    if d.is_null() || (*d).syncing {
        return;
    }
    let source = crate::calendar_dialog_source();
    let view = source.coordinator.as_ref().map(|c| c.view());
    let view = view.as_deref();
    let current = view
        .and_then(|v| match (*d).state.page {
            CalendarPage::Yandex => (*d).state.selected_profile(v).map(|p| p.interval_minutes),
            CalendarPage::Google => (*d)
                .state
                .selected_google_account(v)
                .map(|account| account.interval_minutes),
        })
        .map(|minutes| minutes.to_string())
        .unwrap_or_default();
    let text = window_text((*d).controls.interval_edit);
    (*d).interval_dirty = text.trim() != current;
}


// ---- T-009 appearance handlers ---------------------------------------------

fn rgb_from_colorref(color: COLORREF) -> [u8; 3] {
    [(color & 0xff) as u8, ((color >> 8) & 0xff) as u8, ((color >> 16) & 0xff) as u8]
}

fn colorref_from_rgb(rgb: [u8; 3]) -> COLORREF {
    COLORREF::from(rgb[0]) | (COLORREF::from(rgb[1]) << 8) | (COLORREF::from(rgb[2]) << 16)
}

/// Identity captured before the native colour chooser: the nested modal loop
/// may change the selection or reconcile a new session generation.
enum ColorIdentity {
    Yandex {
        key: ProfileKey,
        principal: Option<Url>,
        href: Url,
    },
    Google {
        target: CalendarCollectionTarget,
    },
}

/// Outcome of the native colour chooser. A nested modal loop may destroy the
/// dialog: after it we must not even read the old Dialog pointer again.
enum ColorChoice {
    Chosen([u8; 3]),
    Cancelled,
    DialogGone,
}

/// Native colour chooser for the selected calendar's draft colour. Cancellation
/// (including a zero error code) is silent; a real dialog error is explained
/// in the dialog notice, never in a modal box and never as a payload. After
/// ChooseColorW returns, the caller-provided generation proves the very same
/// dialog instance is still alive before any pointer is dereferenced.
unsafe fn choose_calendar_color(
    hwnd: HWND,
    generation: u64,
    initial: [u8; 3],
) -> ColorChoice {
    if !dialog_is_current(hwnd, generation) {
        return ColorChoice::DialogGone;
    }
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return ColorChoice::DialogGone;
    }
    let mut custom = (*d).custom_colors;
    let mut chooser: CHOOSECOLORW = zeroed();
    chooser.lStructSize = size_of::<CHOOSECOLORW>() as u32;
    chooser.hwndOwner = hwnd;
    chooser.rgbResult = colorref_from_rgb(initial);
    chooser.lpCustColors = custom.as_mut_ptr();
    chooser.Flags = CC_FULLOPEN | CC_RGBINIT;
    let chosen = ChooseColorW(&mut chooser);
    // ChooseColorW runs a nested message loop. From here until the check we
    // touch no Dialog field and no cached source: the window may be gone.
    let code = if chosen == 0 { CommDlgExtendedError() } else { 0 };
    if !dialog_is_current(hwnd, generation) {
        return ColorChoice::DialogGone;
    }
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return ColorChoice::DialogGone;
    }
    if chosen == 0 {
        if code != 0 {
            (*d).state.set_notice(Notice::warning(format!(
                "Диалог выбора цвета завершился ошибкой (код {code}).",
            )));
        }
        return ColorChoice::Cancelled;
    }
    (*d).custom_colors = custom;
    ColorChoice::Chosen(rgb_from_colorref(chooser.rgbResult))
}

/// True when the coordinator exists and supplies a fresh view. The dialog never
/// caches a view for an appearance edit.
fn current_coordinator() -> Option<(Arc<CalendarCoordinator>, Arc<CalendarView>)> {
    let source = crate::calendar_dialog_source();
    let coordinator = source.coordinator?;
    let view = coordinator.view();
    Some((coordinator, view))
}

/// After one draft edit: if preview is already active, re-render the draft over
/// the FRESH view (so it stays the preview of the edited draft). On a failed
/// preview the old frame remains and the explanation is shown; the draft is
/// still a draft and can be corrected or discarded.
unsafe fn after_appearance_edit(hwnd: HWND) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    if (*d).state.appearance_previewing {
        if let Some(draft) = (*d).state.appearance_draft.clone() {
            if let Err(error) = crate::preview_calendar_appearance((*d).owner, &draft) {
                (*d).state.set_notice(Notice::warning(format!(
                    "Черновик изменён, но предпросмотр не показан: {error}",
                )));
            }
        }
    }
    refresh_view(hwnd);
}

/// Cancel, the title-bar X and Esc share this: drop only the appearance draft
/// (main restores the saved appearance from the current view) and close the
/// dialog. No network, subscription, login or coordinator state is rolled back.
unsafe fn close_dialog_discarding_appearance(hwnd: HWND) {
    let d = dialog_ptr(hwnd);
    if !d.is_null() {
        let owner = (*d).owner;
        // Closing the dialog during a Google sign-in cancels the attempt this
        // exact window started, synchronously through its handle. A committed
        // write cannot be cancelled and is never claimed as cancelled.
        let generation = (*d).generation;
        (*d).state.google_login_closed(generation);
        if !owner.is_null() && IsWindow(owner) != 0 {
            crate::cancel_calendar_appearance_preview(owner);
        } else {
            crate::drop_calendar_appearance_preview();
        }
    }
    DestroyWindow(hwnd);
}

/// The commands of one provider's own form belong to that page only. The
/// Yandex button is the dialog's default pushbutton (BS_DEFPUSHBUTTON): Enter
/// on the Google page would otherwise deliver ID_CONNECT and read hidden
/// Yandex fields. The guard also rejects every hidden page-only command from
/// an accidental or stale message.
/// T-001: every ring-appearance command moved to «Расписания…»: visibility,
/// colour, thickness, shared gap/weekdays and their preview/save. They are
/// refused on every page and their controls are not created at all, so no
/// working duplicate can remain in «Календари».
fn moved_calendar_style_command(id: usize) -> bool {
    matches!(
        id,
        ID_VISIBLE
            | ID_COLOR
            | ID_THICKNESS_DEC
            | ID_THICKNESS_INC
            | ID_GAP_DEC
            | ID_GAP_INC
            | ID_DAYS_INSIDE
            | ID_DAYS_OUTSIDE
            | ID_PREVIEW_APPEARANCE
            | ID_APPLY_APPEARANCE
    )
}

fn command_allowed_on_page(page: CalendarPage, id: usize) -> bool {
    if moved_calendar_style_command(id) {
        return false;
    }
    match id {
        ID_CONNECT => page == CalendarPage::Yandex,
        ID_GOOGLE_LOGIN | ID_GOOGLE_REAUTH | ID_GOOGLE_CANCEL_LOGIN | ID_GOOGLE_SETUP => {
            page == CalendarPage::Google
        }
        _ => true,
    }
}

/// Result of the ONE modal Google JSON picker. Its nested message loop may
/// destroy this dialog, so the caller checks dialog_is_current() before it
/// touches any pointer again.
enum GoogleJsonChoice {
    DialogGone,
    Cancelled,
    Failed(u32),
    Chosen(std::path::PathBuf),
}

/// Open the system file picker for the Google Desktop JSON. ONLY the explicit
/// «Выбрать JSON клиента…» button (ID_GOOGLE_SETUP) reaches this function:
/// opening the page and Google sign-in never open Explorer/files.
/// OFN_NOCHANGEDIR keeps the process working directory untouched.
unsafe fn choose_google_client_json(hwnd: HWND, generation: u64) -> GoogleJsonChoice {
    if !dialog_is_current(hwnd, generation) {
        return GoogleJsonChoice::DialogGone;
    }
    let mut file_buffer = vec![0u16; 32768];
    let filter: Vec<u16> = "JSON клиента OAuth (*.json)\0*.json\0Все файлы (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title = wide("Выберите JSON OAuth-клиента Desktop");
    let mut picker: OPENFILENAMEW = zeroed();
    picker.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    picker.hwndOwner = hwnd;
    picker.lpstrFilter = filter.as_ptr();
    picker.nFilterIndex = 1;
    picker.lpstrFile = file_buffer.as_mut_ptr();
    picker.nMaxFile = file_buffer.len() as u32;
    picker.lpstrTitle = title.as_ptr();
    picker.Flags = OFN_EXPLORER
        | OFN_FILEMUSTEXIST
        | OFN_PATHMUSTEXIST
        | OFN_NOCHANGEDIR
        | OFN_HIDEREADONLY;
    let chosen = GetOpenFileNameW(&mut picker);
    let code = if chosen == 0 { CommDlgExtendedError() } else { 0 };
    // The modal picker ran a nested loop and could destroy this window while
    // it was open. Touch no pointer until this liveness proof has passed.
    if !dialog_is_current(hwnd, generation) {
        return GoogleJsonChoice::DialogGone;
    }
    if chosen == 0 {
        return if code != 0 {
            GoogleJsonChoice::Failed(code)
        } else {
            GoogleJsonChoice::Cancelled
        };
    }
    let len = file_buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(file_buffer.len());
    let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&file_buffer[..len]));
    GoogleJsonChoice::Chosen(path)
}

/// All button clicks. Every branch reads the source fresh: no cached view or
/// pointer survives a mailbox call, and the model receives the exact view the
/// row was built from.
unsafe fn on_click(hwnd: HWND, id: usize) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    if !command_allowed_on_page((*d).state.page, id) {
        return;
    }
    match id {
        ID_PAGE_YANDEX | ID_PAGE_GOOGLE => {
            // A pure view switch: no coordinator command, no login start and
            // no loss of an armed confirmation or an own sign-in watch.
            let page = if id == ID_PAGE_YANDEX {
                CalendarPage::Yandex
            } else {
                CalendarPage::Google
            };
            (*d).state.set_page(page);
            // A page switch starts the new page at its top (no stale scroll).
            (*d).scroll_pos = 0;
            layout_dialog(hwnd);
            refresh_view(hwnd);
        }
        ID_CONNECT => {
            let login = window_text((*d).controls.login_edit);
            let password = window_text((*d).controls.password_edit);
            let source = crate::calendar_dialog_source();
            let Some(coordinator) = source.coordinator.clone() else {
                (*d).state.set_notice(
                    Notice::warning("Календари ещё запускаются или недоступны."));
                refresh_view(hwnd);
                return;
            };
            let view = coordinator.view();
            let attempt = (*d)
                .state
                .attempt_login(coordinator.as_ref(), &view, &login, &password);
            if attempt.clears_password() {
                let empty = wide("");
                SetWindowTextW((*d).controls.password_edit, empty.as_ptr());
            }
            refresh_view(hwnd);
        }
        ID_GOOGLE_LOGIN => {
            let source = crate::calendar_dialog_source();
            let Some(coordinator) = source.coordinator.clone() else {
                (*d).state.google_hint_notice(
                    Notice::warning("Календари ещё запускаются или недоступны."));
                refresh_view(hwnd);
                return;
            };
            let generation = (*d).generation;
            (*d).state.google_login_start(coordinator.as_ref(), generation);
            refresh_view(hwnd);
        }
        ID_GOOGLE_REAUTH => {
            let source = crate::calendar_dialog_source();
            let Some(coordinator) = source.coordinator.clone() else {
                (*d).state.google_hint_notice(
                    Notice::warning("Календари ещё запускаются или недоступны."));
                refresh_view(hwnd);
                return;
            };
            let view = coordinator.view();
            let generation = (*d).generation;
            (*d).state
                .google_reauth_start(coordinator.as_ref(), &view, generation);
            refresh_view(hwnd);
        }
        ID_GOOGLE_CANCEL_LOGIN => {
            let generation = (*d).generation;
            (*d).state.google_cancel_login_click(generation);
            refresh_view(hwnd);
        }
        ID_GOOGLE_SETUP => {
            // The ONLY file-picker entry of the dialog (explicit button only).
            let generation = (*d).generation;
            match choose_google_client_json(hwnd, generation) {
                GoogleJsonChoice::DialogGone => return,
                GoogleJsonChoice::Cancelled => {
                    // Cancellation changes nothing and keeps any previous path.
                    if !dialog_is_current(hwnd, generation) {
                        return;
                    }
                    let d = dialog_ptr(hwnd);
                    if !d.is_null() {
                        (*d).state.google_hint = Some(
                            "Выбор JSON клиента отменён — настройки Google не изменены."
                                .to_owned(),
                        );
                    }
                    refresh_view(hwnd);
                }
                GoogleJsonChoice::Failed(code) => {
                    if !dialog_is_current(hwnd, generation) {
                        return;
                    }
                    let d = dialog_ptr(hwnd);
                    if d.is_null() {
                        return;
                    }
                    let text = format!(
                        "Выбор JSON клиента не выполнен (код {code}). Прежний путь не изменён."
                    );
                    (*d).state.google_hint = Some(text.clone());
                    (*d).state.set_notice(Notice::warning(text));
                    refresh_view(hwnd);
                }
                GoogleJsonChoice::Chosen(path) => {
                    if !dialog_is_current(hwnd, generation) {
                        return;
                    }
                    // Only the selected local JSON is validated (bounded read)
                    // and the tiny pointer file is written atomically: no
                    // network, no browser and no copy of the JSON happen here.
                    let result = crate::google::save_desktop_client_path(&path);
                    if !dialog_is_current(hwnd, generation) {
                        return;
                    }
                    let d = dialog_ptr(hwnd);
                    if d.is_null() {
                        return;
                    }
                    match result {
                        Ok(()) => {
                            let restart =
                                crate::google::client_config_was_loaded_in_process();
                            (*d).state.set_notice(google_setup_saved_notice(restart));
                            (*d).state.google_hint =
                                Some(google_setup_saved_hint(restart).to_owned());
                        }
                        Err(error) => {
                            let text = format!("JSON клиента не сохранён: {error}");
                            (*d).state.google_hint = Some(text.clone());
                            (*d).state.set_notice(Notice::error(text));
                        }
                    }
                    refresh_view(hwnd);
                }
            }
        }
        ID_PAUSE => {
            let source = crate::calendar_dialog_source();
            let Some(coordinator) = source.coordinator.clone() else {
                return;
            };
            let view = coordinator.view();
            let auto = SendMessageW((*d).controls.pause, BM_GETCHECK, 0, 0) as u32
                == BST_CHECKED as u32;
            (*d).state.set_paused(coordinator.as_ref(), &view, !auto);
            refresh_view(hwnd);
        }
        ID_SUBSCRIBE => {
            let source = crate::calendar_dialog_source();
            let Some(coordinator) = source.coordinator.clone() else {
                return;
            };
            let view = coordinator.view();
            let Some(subscribed) = (*d).state.selected_subscription(&view) else {
                (*d).state.set_notice(Notice::warning(
                    "Сначала выберите строку календаря в списке.",
                ));
                refresh_view(hwnd);
                return;
            };
            // The caption is derived from the view; the click toggles that
            // one highlighted calendar ONLY (never account deletion).
            (*d).state.set_selected(coordinator.as_ref(), &view, !subscribed);
            refresh_view(hwnd);
        }
        ID_INTERVAL_APPLY => {
            let source = crate::calendar_dialog_source();
            let Some(coordinator) = source.coordinator.clone() else {
                return;
            };
            let text = window_text((*d).controls.interval_edit);
            let view = coordinator.view();
            let notice = (*d).state.set_interval(coordinator.as_ref(), &view, &text);
            if notice.level != NoticeLevel::Warning && notice.level != NoticeLevel::Error {
                (*d).interval_dirty = false;
            }
            refresh_view(hwnd);
        }
        ID_REFRESH => {
            let source = crate::calendar_dialog_source();
            if let Some(coordinator) = source.coordinator.clone() {
                let view = coordinator.view();
                (*d).state.refresh_now(coordinator.as_ref(), &view);
                refresh_view(hwnd);
            }
        }
        ID_RETRY => {
            let source = crate::calendar_dialog_source();
            if let Some(coordinator) = source.coordinator.clone() {
                let view = coordinator.view();
                (*d).state.retry_now(coordinator.as_ref(), &view);
                refresh_view(hwnd);
            }
        }
        ID_DISCONNECT => {
            let source = crate::calendar_dialog_source();
            if let Some(coordinator) = source.coordinator.clone() {
                let view = coordinator.view();
                (*d).state.disconnect_click(coordinator.as_ref(), &view);
                refresh_view(hwnd);
            }
        }
        ID_RETRY_DELETE => {
            let source = crate::calendar_dialog_source();
            if let Some(coordinator) = source.coordinator.clone() {
                let view = coordinator.view();
                (*d).state.retry_disconnect(coordinator.as_ref(), &view);
                refresh_view(hwnd);
            }
        }
        ID_VISIBLE => {
            let Some((_coordinator, view)) = current_coordinator() else {
                (*d).state.set_notice(Notice::warning("Календари ещё запускаются или недоступны."));
                refresh_view(hwnd);
                return;
            };
            let checked = SendMessageW((*d).controls.visibility, BM_GETCHECK, 0, 0) as u32
                == BST_CHECKED as u32;
            (*d).state.set_draft_visibility(&view, checked);
            after_appearance_edit(hwnd);
        }
        ID_DAYS_INSIDE | ID_DAYS_OUTSIDE => {
            let Some((_coordinator, view)) = current_coordinator() else {
                (*d).state.set_notice(Notice::warning("Календари ещё запускаются или недоступны."));
                refresh_view(hwnd);
                return;
            };
            let placement = if id == ID_DAYS_INSIDE {
                WeekdaysPlacement::Inside
            } else {
                WeekdaysPlacement::Outside
            };
            (*d).state.set_draft_weekdays(&view, placement);
            after_appearance_edit(hwnd);
        }
        ID_COLOR => {
            let generation = (*d).generation;
            let Some((_coordinator, view)) = current_coordinator() else {
                (*d).state.set_notice(Notice::warning("Календари ещё запускаются или недоступны."));
                refresh_view(hwnd);
                return;
            };
            let Some((_, style)) = (*d).state.selected_draft_style(&view) else {
                (*d).state.set_notice(Notice::warning("Сначала выберите календарь в списке."));
                refresh_view(hwnd);
                return;
            };
            let initial = style.color;
            // Capture a provider-typed identity before the nested colour dialog.
            // The ACTIVE page owns the row: both pages may have a selected
            // calendar, so the provider is never guessed from "who is Some".
            let identity = if (*d).state.is_google_page() {
                match (*d).state.selected_google_target(&view) {
                    Some(target) => ColorIdentity::Google { target },
                    None => {
                        (*d).state.set_notice(
                            Notice::warning("Сначала выберите календарь в списке."));
                        refresh_view(hwnd);
                        return;
                    }
                }
            } else if let (Some(profile), Some(collection)) = (
                (*d).state.selected_profile(&view),
                (*d).state.selected_collection(&view),
            ) {
                ColorIdentity::Yandex {
                    key: profile.key.clone(),
                    principal: profile.principal.clone(),
                    href: collection.href.clone(),
                }
            } else {
                (*d).state.set_notice(Notice::warning("Сначала выберите календарь в списке."));
                refresh_view(hwnd);
                return;
            };
            match choose_calendar_color(hwnd, generation, initial) {
                ColorChoice::DialogGone => return,
                ColorChoice::Cancelled => {
                    if !dialog_is_current(hwnd, generation) {
                        return;
                    }
                    let d = dialog_ptr(hwnd);
                    if d.is_null() {
                        return;
                    }
                    refresh_view(hwnd);
                }
                ColorChoice::Chosen(color) => {
                    // The nested colour dialog can destroy this window. Check
                    // the unique generation BEFORE dereferencing any pointer.
                    if !dialog_is_current(hwnd, generation) {
                        return;
                    }
                    let d = dialog_ptr(hwnd);
                    if d.is_null() {
                        return;
                    }
                    let Some((_coordinator, fresh_view)) = current_coordinator() else {
                        (*d).state.set_notice(Notice::warning(
                            "Календари ещё запускаются или недоступны.",
                        ));
                        refresh_view(hwnd);
                        return;
                    };
                    // Re-read the fresh view and the selected identity: a
                    // vanished account/principal/href, a moved selection or a
                    // new Google session generation must never receive the
                    // chosen colour for a neighbour or for a stale draft row.
                    let was_previewing = (*d).state.appearance_previewing;
                    (*d).state.observe(&fresh_view);
                    (*d).state.ensure_selection(&fresh_view);
                    // observe() can end the preview either by a successful
                    // receipt or by vanished rows. Its caller normally does
                    // this check in refresh_view, but this direct observe path
                    // must also drop the ShellState copy before refreshing.
                    let preview_ended = was_previewing && !(*d).state.appearance_previewing;
                    let same_identity = match &identity {
                        ColorIdentity::Yandex { key, principal, href } => {
                            (*d).state.selected_account.as_ref() == Some(key)
                                && (*d).state.selected_calendar.as_ref() == Some(href)
                                && fresh_view.profile_by_key(key).is_some_and(|profile| {
                                    &profile.principal == principal
                                        && profile.collections.iter().any(|c| &c.href == href)
                                })
                        }
                        ColorIdentity::Google { target } => {
                            (*d).state.selected_google_target(&fresh_view).as_ref()
                                == Some(target)
                        }
                    };
                    let same_row = match &identity {
                        ColorIdentity::Yandex { .. } => {
                            (*d).state.selected_draft_row(&fresh_view).is_some()
                        }
                        ColorIdentity::Google { .. } => {
                            (*d).state.selected_google_draft_row(&fresh_view).is_some()
                        }
                    };
                    if same_identity && same_row {
                        (*d).state.set_draft_color(&fresh_view, color);
                    } else {
                        (*d).state.set_notice(Notice::warning(
                            "Выбор календаря или его владелец изменился во время выбора цвета; цвет не применён.",
                        ));
                    }
                    if preview_ended {
                        crate::cancel_calendar_appearance_preview((*d).owner);
                    }
                    after_appearance_edit(hwnd);
                }
            }
        }
        ID_PREVIEW_APPEARANCE => {
            if current_coordinator().is_none() {
                (*d).state.set_notice(Notice::warning("Календари ещё запускаются или недоступны."));
                refresh_view(hwnd);
                return;
            }
            let Some(draft) = (*d).state.appearance_draft.clone() else {
                (*d).state.set_notice(Notice::warning("Черновик оформления ещё не готов."));
                refresh_view(hwnd);
                return;
            };
            match crate::preview_calendar_appearance((*d).owner, &draft) {
                Ok(()) => {
                    (*d).state.appearance_previewing = true;
                    (*d).state.set_notice(Notice::info(
                        "Предпросмотр показан поверх свежих данных. Это черновик; сохранение ещё не выполнено.",
                    ));
                }
                Err(error) => {
                    (*d).state.set_notice(Notice::error(error));
                }
            }
            refresh_view(hwnd);
        }
        ID_APPLY_APPEARANCE => {
            let Some((coordinator, view)) = current_coordinator() else {
                (*d).state.set_notice(Notice::warning("Календари ещё запускаются или недоступны."));
                refresh_view(hwnd);
                return;
            };
            let Some(draft) = (*d).state.appearance_draft.clone() else {
                (*d).state.set_notice(Notice::warning("Черновик оформления ещё не готов."));
                refresh_view(hwnd);
                return;
            };
            // Validate the complete draft through the same fresh-view preview
            // path BEFORE queueing the atomic save: overflow is refused with
            // its explanation and nothing is clamped or persisted.
            match crate::preview_calendar_appearance((*d).owner, &draft) {
                Ok(()) => {
                    (*d).state.appearance_previewing = true;
                    (*d).state.save_appearance(coordinator.as_ref(), &view);
                }
                Err(error) => {
                    (*d).state.set_notice(Notice::error(error));
                }
            }
            refresh_view(hwnd);
        }
        ID_GAP_DEC | ID_GAP_INC => {
            let Some((_coordinator, view)) = current_coordinator() else {
                return;
            };
            let Some(draft) = (*d).state.appearance_draft.clone() else {
                return;
            };
            let old = draft.appearance.gap;
            let next = if id == ID_GAP_DEC {
                old.saturating_sub(1)
            } else {
                (old + 1).min(MAX_RING_GAP)
            };
            if next != old {
                (*d).state.set_draft_gap(&view, next);
                after_appearance_edit(hwnd);
            }
        }
        ID_THICKNESS_DEC | ID_THICKNESS_INC => {
            let Some((_coordinator, view)) = current_coordinator() else {
                return;
            };
            let Some(old) = (*d).state.selected_draft_style(&view).map(|(_, style)| style.thickness) else {
                (*d).state.set_notice(Notice::warning("Сначала выберите календарь в списке."));
                refresh_view(hwnd);
                return;
            };
            let next = if id == ID_THICKNESS_DEC {
                old.saturating_sub(1).max(MIN_CALENDAR_THICKNESS)
            } else {
                (old + 1).min(MAX_CALENDAR_THICKNESS)
            };
            if next != old {
                (*d).state.set_draft_thickness(&view, next);
                after_appearance_edit(hwnd);
            }
        }
        _ => {}
    }
}

unsafe fn on_command(hwnd: HWND, wparam: WPARAM, _lparam: LPARAM) {
    let id = (wparam & 0xffff) as usize;
    let code = ((wparam >> 16) & 0xffff) as u32;
    if id == ID_ACCOUNTS && code == LBN_SELCHANGE as u32 {
        on_account_selected(hwnd);
        return;
    }
    if id == ID_CALENDARS && code == LBN_SELCHANGE as u32 {
        on_calendar_selected(hwnd);
        return;
    }
    if id == ID_INTERVAL && code == EN_CHANGE as u32 {
        on_interval_edited(hwnd);
        return;
    }
    if code == BN_CLICKED as u32 {
        if id == IDCANCEL {
            close_dialog_discarding_appearance(hwnd);
            return;
        }
        on_click(hwnd, id);
    }
}

unsafe fn on_get_minmaxinfo(hwnd: HWND, lparam: LPARAM) {
    let d = dialog_ptr(hwnd);
    let info = lparam as *mut MINMAXINFO;
    if d.is_null() || info.is_null() {
        return;
    }
    let mut min_x = scale_dip(DIALOG_MIN_WIDTH_DIP, (*d).dpi);
    let mut min_y = scale_dip(DIALOG_MIN_HEIGHT_DIP, (*d).dpi);
    if let Some(work) = work_area_for(hwnd) {
        // On a small work area the user must still be able to shrink the
        // window to it. Below the 720-DIP virtual minimum the dialog's own
        // vertical scrollbar keeps every block (including appearance) reachable.
        min_x = min_x.min((work.right - work.left).max(1));
        min_y = min_y.min((work.bottom - work.top).max(1));
    }
    (*info).ptMinTrackSize.x = min_x;
    (*info).ptMinTrackSize.y = min_y;
}

unsafe fn on_dpi_changed(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    let new_dpi = (wparam & 0xffff) as u32;
    if new_dpi != 0 && new_dpi != (*d).dpi {
        let new_font = make_font(new_dpi);
        if !new_font.is_null() {
            for control in (*d).controls.all() {
                if !control.is_null() {
                    SendMessageW(control, WM_SETFONT, new_font as WPARAM, 1);
                }
            }
            let old_font = (*d).font;
            (*d).font = new_font;
            (*d).dpi = new_dpi;
            if !old_font.is_null() {
                DeleteObject(old_font);
            }
        } else {
            (*d).dpi = new_dpi;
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
    layout_dialog(hwnd);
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
    layout_dialog(hwnd);
    refresh_view(hwnd);
    Ok(())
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
        WM_VSCROLL => {
            let d = dialog_ptr(hwnd);
            if !d.is_null() {
                let code = (wparam & 0xffff) as i32;
                let mut client: RECT = std::mem::zeroed();
                let page = if GetClientRect(hwnd, &mut client) != 0 {
                    (client.bottom - client.top).max(1)
                } else {
                    1
                };
                let line = scale_dip(SCROLL_LINE_DIP, (*d).dpi);
                let here = (*d).scroll_pos;
                let max = (*d).max_scroll;
                let target = match code {
                    SB_LINEUP => Some(here - line),
                    SB_LINEDOWN => Some(here + line),
                    SB_PAGEUP => Some(here - page),
                    SB_PAGEDOWN => Some(here + page),
                    SB_TOP => Some(0),
                    SB_BOTTOM => Some(max),
                    SB_THUMBPOSITION | SB_THUMBTRACK => {
                        Some((((wparam >> 16) & 0xffff) as u16 as i16) as i32)
                    }
                    _ => None,
                };
                if let Some(target) = target {
                    scroll_dialog(hwnd, 0, Some(target));
                }
            }
            0
        }
        WM_MOUSEWHEEL => {
            let d = dialog_ptr(hwnd);
            if !d.is_null() && (*d).max_scroll > 0 {
                let delta = (((wparam >> 16) & 0xffff) as u16 as i16) as i32;
                if delta != 0 {
                    let direction = if delta > 0 { -1 } else { 1 };
                    let step = scale_dip(SCROLL_LINE_DIP, (*d).dpi) * 3;
                    scroll_dialog(hwnd, direction * step, None);
                }
            }
            0
        }
        WM_TIMER if wparam == TIMER_STARTUP_POLL || wparam == TIMER_GOOGLE_LOGIN_POLL => {
            // refresh_view arms/kills the timer from the snapshot it shows.
            // Never re-read the source here: that was the lost-error race.
            refresh_view(hwnd);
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
        WM_CALENDAR_DIALOG_REFRESH => {
            refresh_view(hwnd);
            0
        }
        WM_CLOSE => {
            close_dialog_discarding_appearance(hwnd);
            0
        }
        WM_KEYDOWN if wparam == VK_ESCAPE as usize => {
            close_dialog_discarding_appearance(hwnd);
            0
        }
        WM_CTLCOLORSTATIC => {
            SetBkMode(wparam as HDC, BK_TRANSPARENT);
            GetSysColorBrush(COLOR_BTNFACE) as LRESULT
        }
        WM_DESTROY => 0,
        WM_NCDESTROY => {
            // Safety net for owner shutdown or a direct DestroyWindow: never
            // leave a draft preview in the main shell after this dialog is gone.
            crate::drop_calendar_appearance_preview();
            let dialog = dialog_ptr(hwnd);
            if !dialog.is_null() {
                // Covers owner shutdown / a direct DestroyWindow that bypassed
                // close_dialog_discarding_appearance(): cancel this window's
                // Google attempt synchronously; closed means no late notice.
                let generation = (*dialog).generation;
                (*dialog).state.google_login_closed(generation);
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            if OPEN_DIALOG.with(|cell| cell.get()) == hwnd {
                OPEN_DIALOG.with(|cell| cell.set(null_mut()));
                OPEN_DIALOG_GENERATION.with(|cell| cell.set(0));
            }
            if !dialog.is_null() && (*dialog).armed {
                let font = (*dialog).font;
                if !font.is_null() {
                    DeleteObject(font);
                }
                drop(Box::from_raw(dialog));
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

// ---- lifecycle and main-window integration --------------------------------

/// The main window forwards its WM_CALENDAR_VIEW_CHANGED here after its own
/// view handling. Pointer-free: the dialog reads the immutable view itself.
pub fn notify_view_changed() {
    let hwnd = OPEN_DIALOG.with(|cell| cell.get());
    if hwnd.is_null() {
        return;
    }
    unsafe {
        PostMessageW(hwnd, WM_CALENDAR_DIALOG_REFRESH, 0, 0);
    }
}

/// The main message loop asks this before TranslateMessage/DispatchMessage so
/// Tab/arrow/Enter/Esc keyboard navigation of the modeless dialog works.
pub fn is_dialog_message(message: &mut MSG) -> bool {
    let hwnd = OPEN_DIALOG.with(|cell| cell.get());
    if hwnd.is_null() {
        return false;
    }
    unsafe { IsDialogMessageW(hwnd, message) != 0 }
}

/// Destroy the open dialog synchronously (owner shutdown); no-op when closed.
pub fn close() {
    let hwnd = OPEN_DIALOG.with(|cell| cell.get());
    if !hwnd.is_null() && unsafe { IsWindow(hwnd) } != 0 {
        unsafe {
            DestroyWindow(hwnd);
        }
    }
}

/// Entry of «Календари → Подключить Google…»: open/re-show the account
/// manager and start the interactive Google sign-in in it. There is no Google
/// password field: the browser flow is the coordinator's own handle, and the
/// dialog keeps that exact attempt/generation for cancellation.
pub(crate) fn open_and_start_google_login(owner: HWND) -> Result<(), String> {
    // The Google menu entry opens the GOOGLE page even in an already-open
    // window; only this explicit command starts the browser sign-in.
    open_page(owner, CalendarPage::Google)?;
    let hwnd = OPEN_DIALOG.with(|cell| cell.get());
    if hwnd.is_null() {
        return Ok(());
    }
    unsafe {
        if IsWindow(hwnd) == 0 {
            return Ok(());
        }
        let d = dialog_ptr(hwnd);
        if d.is_null() {
            return Ok(());
        }
        let generation = (*d).generation;
        let source = crate::calendar_dialog_source();
        if let Some(coordinator) = source.coordinator.clone() {
            (*d).state.google_login_start(coordinator.as_ref(), generation);
        } else {
            (*d).state.google_hint_notice(Notice::warning(
                "Календари ещё запускаются или недоступны.",
            ));
        }
        refresh_view(hwnd);
    }
    Ok(())
}

/// Put keyboard focus on the first real control of the chosen page.
unsafe fn focus_page_control(hwnd: HWND, page: CalendarPage) {
    let d = dialog_ptr(hwnd);
    if d.is_null() {
        return;
    }
    let target = match page {
        CalendarPage::Yandex => (*d).controls.login_edit,
        CalendarPage::Google => (*d).controls.google_login,
    };
    if !target.is_null() && IsWindow(target) != 0 {
        SetFocus(target);
    }
}

/// Open (or re-show) the single modeless account window on the requested
/// page. For an already-open window the page is switched in place: state,
/// selection, draft and an own sign-in watch are all preserved, and no
/// command is sent by the opening itself.
pub(crate) fn open_page(owner: HWND, page: CalendarPage) -> Result<(), String> {
    let existing = OPEN_DIALOG.with(|cell| cell.get());
    if !existing.is_null() && unsafe { IsWindow(existing) } != 0 {
        unsafe {
            let d = dialog_ptr(existing);
            if !d.is_null() {
                (*d).state.set_page(page);
                // Reopening from the menu always starts the page at its top.
                (*d).scroll_pos = 0;
            }
        }
        unsafe {
            if IsIconic(existing) != 0 {
                ShowWindow(existing, SW_RESTORE);
            } else {
                ShowWindow(existing, SW_SHOW);
            }
            SetForegroundWindow(existing);
        }
        unsafe {
            layout_dialog(existing);
            refresh_view(existing);
            focus_page_control(existing, page);
        }
        return Ok(());
    }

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
    let mut width = scale_dip(DIALOG_WIDTH_DIP, dpi);
    let mut height = scale_dip(DIALOG_HEIGHT_DIP, dpi);
    if let Some(work) = unsafe { work_area_for(owner) } {
        // Never start larger than the work area: at high DPI or on a small
        // screen the bottom stays visible because layout_dialog adds its own
        // vertical scrollbar when the client is shorter than 720 DIP.
        width = width.min((work.right - work.left).max(1));
        height = height.min((work.bottom - work.top).max(1));
    }
    let (x, y) = unsafe { placement(owner, width, height) };
    let generation = next_dialog_generation();
    let mut initial_state = DialogState::default();
    initial_state.page = page;
    let dialog_pointer = Box::into_raw(Box::new(Dialog {
        hwnd: null_mut(),
        generation,
        owner,
        hinstance,
        controls: Controls::empty(),
        state: initial_state,
        dpi,
        font: null_mut(),
        armed: false,
        creation_error: None,
        account_keys: Vec::new(),
        calendar_keys: Vec::new(),
        interval_for: None,
        interval_dirty: false,
        syncing: false,
        scroll_pos: 0,
        max_scroll: 0,
        // WS_VSCROLL creates a visible standard bar; the first layout
        // hides it when the whole content already fits.
        scrollbar_shown: true,
        account_rows: Vec::new(),
        calendar_rows: Vec::new(),
        custom_colors: [0; 16],
    }));
    let title = wide(DIALOG_TITLE);
    let ex_style = WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT;
    let style = WS_POPUP
        | WS_CAPTION
        | WS_SYSMENU
        | WS_THICKFRAME
        | WS_MINIMIZEBOX
        | WS_MAXIMIZEBOX
        | WS_VSCROLL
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
            dialog_pointer as *const std::ffi::c_void,
        )
    };
    if hwnd.is_null() {
        let error = unsafe { GetLastError() };
        let (creation_error, font) = unsafe {
            (
                (*dialog_pointer).creation_error.clone(),
                (*dialog_pointer).font,
            )
        };
        if !font.is_null() {
            unsafe {
                DeleteObject(font);
                (*dialog_pointer).font = null_mut();
            }
        }
        unsafe {
            drop(Box::from_raw(dialog_pointer));
        }
        return Err(creation_error
            .unwrap_or_else(|| format!("CreateWindowExW failed (GetLastError={error})")));
    }
    // From now on WM_NCDESTROY owns the box.
    unsafe {
        (*dialog_pointer).armed = true;
    }
    OPEN_DIALOG.with(|cell| cell.set(hwnd));
    OPEN_DIALOG_GENERATION.with(|cell| cell.set(generation));
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        focus_page_control(hwnd, page);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
