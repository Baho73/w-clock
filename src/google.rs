//! M-GOOGLE: Google OAuth 2.0 Desktop login for W-Clock.
//!
//! A Desktop client JSON is loaded only when the user explicitly asks to
//! connect Google, from the absolute path remembered by the dialog button
//! (the legacy `W_CLOCK_GOOGLE_CLIENT_FILE` is a fallback only when no path was
//! selected). The browser is opened only by that command, through
//! `ShellExecuteW` with no command line. The flow uses one-time random state
//! and PKCE S256 with a temporary
//! `127.0.0.1` loopback callback, exchanges the code at a fixed HTTPS endpoint,
//! and verifies the account `sub` through HTTPS UserInfo with the issued
//! access token. Only the openid and two read-only Calendar scopes are asked.
//! No storage, vault, UI, synchronization or network work starts at load time.
//!
//! The HTTPS transport (OS-verified rustls/ring, no redirects, bounded bodies
//! and timeouts) is behind `GoogleHttpTransport`, which tests and T-003
//! replace with a fake. T-003 adds the read-only Calendar API v3 reader in
//! `calendar.rs`: complete bounded calendarList/events pages, event-id-keyed
//! dated instances and classified HTTP failures.

#![allow(dead_code, unused_imports)]

// START_MODULE_CONTRACT
//   PURPOSE: Obtain Google Desktop OAuth tokens and refresh them for W-Clock, with a verified Google sub binding them to the OAuth client; read Google Calendar API v3 lists through the same transport seam.
//   SCOPE: On-demand Desktop client JSON config, one-time state + PKCE S256, one-shot bounded 127.0.0.1 callback with deadline/cancel, ShellExecuteW system-browser launch, fixed HTTPS code exchange/UserInfo/refresh, scope and sub validation, refresh-token retention/rotation, and T-003 calendarList/events page reading with opaque-id encoding, event-id cancellation semantics, week overlap and classified failures. No UI, vault, storage, sync decisions, token refresh here or network transport implementation.
//   DEPENDS: M-CALENDAR-SYNC (GoogleClientId, GoogleSub, GoogleTokenBinding), M-CALENDAR (CalendarWeek)
//   LINKS: M-GOOGLE, V-M-GOOGLE, M-CALENDAR-SYNC
// END_MODULE_CONTRACT

// START_MODULE_MAP
//   config::GoogleClientConfig - on-demand Desktop JSON from the path remembered by the dialog button (legacy W_CLOCK_GOOGLE_CLIENT_FILE is only a fallback); absolute local path validation, bounded reads, atomic pointer, endpoint fields ignored; safe config errors point to the button (Yandex is unaffected).
//   pkce::Pkce / random_urlsafe - CSPRNG one-time state and PKCE verifier with S256 challenge.
//   callback::CallbackServer - temporary 127.0.0.1 listener; strict Host, /callback path and query; bounded headers; deadline and cancel; one callback only.
//   callback::GoogleLoginCancel - shared cancellation flag for a pending login.
//   browser::SystemBrowser - ShellExecuteW('open', URL) with NULL lpParameters; fixed accounts.google.com authorization URL only.
//   http::GoogleHttpTransport - replaceable synchronous HTTPS seam (used by tests and T-003).
//   http::GoogleHttpsTransport - production ureq/rustls+ring PlatformVerifier transport: fixed hosts, no redirects, no proxy, bounded headers/body, timeouts.
//   oauth::GoogleOAuth - login(), reauthorize(), refresh(): code exchange, UserInfo-verified sub, exact three scopes, refresh-token retention/rotation.
//   oauth::GoogleTokenSet / GoogleBoundTokens - protected token values with redacted Debug, bound to clientId + verified sub.
//   oauth::GoogleLoginError - content-free login failures (cancelled, denied, state mismatch, missing scope/refresh, account/client mismatch, invalid_grant).
//   calendar::GoogleCalendarReader - all-page calendarList (showHidden=true) and expanded week events (singleEvents/showDeleted, timeMin/timeMax/timeZone) over GoogleHttpTransport; freeBusyReader and user-hidden calendars stay identifiable.
//   calendar::GoogleCalendarLimits - max_pages / max_items / max_response_bytes / max_page_token_bytes bounds.
//   calendar::GoogleCalendar / GoogleAccessRole - calendarList entry plus freeBusyReader-vs-reading role and can_read_events().
//   calendar::GoogleCalendarError / GoogleRetryAfter - 401, 403 quota-vs-access-vs-other, 404, 429, 5xx classification and Retry-After; content-free.
// END_MODULE_MAP

mod browser;
mod calendar;
mod callback;
mod config;
mod http;
mod oauth;
mod pkce;

pub use browser::{GoogleBrowser, GoogleBrowserError, SystemBrowser};
pub use calendar::{
    GoogleAccessRole, GoogleCalendar, GoogleCalendarError, GoogleCalendarLimits,
    GoogleCalendarReader, GoogleRetryAfter,
};
pub use callback::{CallbackProblem, GoogleLoginCancel};
pub use config::{
    save_desktop_client_path, GoogleClientConfig, GoogleClientConfigError, GoogleClientSetupError,
    GOOGLE_CLIENT_CONFIG_ENV, GOOGLE_CLIENT_PATH_FILE_NAME,
};
pub use http::{
    GoogleHttpError, GoogleHttpLimits, GoogleHttpMethod, GoogleHttpRequest, GoogleHttpResponse,
    GoogleHttpTransport, GoogleHttpsTransport, GOOGLE_ALLOWED_HOSTS,
};
pub use oauth::{
    GoogleBoundTokens, GoogleLoginError, GoogleOAuth, GoogleRefreshFailure, GoogleStoredTokenError, GoogleTokenSet,
    GOOGLE_AUTHORIZATION_ENDPOINT, GOOGLE_LOGIN_TIMEOUT, GOOGLE_SCOPES,
    GOOGLE_SCOPE_CALENDAR_EVENTS_READONLY, GOOGLE_SCOPE_CALENDAR_LIST_READONLY,
    GOOGLE_SCOPE_OPENID, GOOGLE_STATE_BYTES, GOOGLE_TOKEN_ENDPOINT, GOOGLE_USERINFO_ENDPOINT,
};


use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::calendar_sync::coordinator::{GoogleDatedInstance, GoogleSync};
use crate::calendar_sync::identity::GoogleCalendarId;
use crate::calendar_sync::identity::GoogleSub;

struct LoadedGoogle {
    oauth: GoogleOAuth,
    reader: GoogleCalendarReader,
}

/// Set once this process has a successfully loaded Desktop client cached in
/// its lazy GoogleAdapter. A path selected BEFORE the first load works without
/// a restart; a replacement of an already loaded client needs the clear
/// restart notice (the adapter's cache is per process). Only a boolean — no
/// path, client id or token is kept here.
static CLIENT_CONFIG_LOADED: AtomicBool = AtomicBool::new(false);

/// True when a Desktop client has already been loaded in this process. The
/// dialog uses it only to choose the success wording after saving a path.
pub fn client_config_was_loaded_in_process() -> bool {
    CLIENT_CONFIG_LOADED.load(Ordering::Relaxed)
}

/// The production Google port of the calendar coordinator.
///
/// Construction reads nothing and opens nothing: the Desktop client file is
/// read only on the first login/reauthorize/refresh/read call (the absolute
/// path remembered by the dialog button, with the legacy env fallback), always
/// here and never in the window UI. The cache is per process: a path selected
/// before the first load works without restart, a replacement of an already
/// loaded client asks for a W-Clock restart. The browser is opened only by
/// `login`/`reauthorize`, i.e. after an explicit command.
pub struct GoogleAdapter {
    loaded: Mutex<Option<Arc<LoadedGoogle>>>,
    browser: Arc<dyn GoogleBrowser>,
    /// Test seam: report the Desktop client settings as unavailable.
    force_unavailable: bool,
}

impl GoogleAdapter {
    /// No config is read, no socket and no browser is opened here.
    pub fn lazy() -> Self {
        Self {
            loaded: Mutex::new(None),
            browser: Arc::new(SystemBrowser),
            force_unavailable: false,
        }
    }

    /// Deterministic unavailable-settings adapter (tests): no env is read,
    /// no socket is opened and the settings error is reported before any work.
    #[cfg(test)]
    pub fn unconfigured() -> Self {
        Self {
            loaded: Mutex::new(None),
            browser: Arc::new(SystemBrowser),
            force_unavailable: true,
        }
    }

    /// Already parsed Desktop config; the HTTPS transport is created here but
    /// nothing is sent until a method is called.
    pub fn from_config(config: GoogleClientConfig) -> Result<Self, GoogleLoginError> {
        let transport: Arc<dyn GoogleHttpTransport> = Arc::new(
            GoogleHttpsTransport::new(GoogleHttpLimits::default())
                .map_err(GoogleLoginError::Transport)?,
        );
        Ok(Self {
            loaded: Mutex::new(Some(Arc::new(LoadedGoogle {
                oauth: GoogleOAuth::new(config, transport.clone(), Arc::new(SystemBrowser)),
                reader: GoogleCalendarReader::new(transport),
            }))),
            browser: Arc::new(SystemBrowser),
            force_unavailable: false,
        })
    }

    /// Explicit collaborators (tests): the caller supplies the transport and
    /// browser, the config is already parsed.
    pub fn from_parts(
        config: GoogleClientConfig,
        transport: Arc<dyn GoogleHttpTransport>,
        browser: Arc<dyn GoogleBrowser>,
    ) -> Self {
        Self {
            loaded: Mutex::new(Some(Arc::new(LoadedGoogle {
                oauth: GoogleOAuth::new(config, transport.clone(), browser.clone()),
                reader: GoogleCalendarReader::new(transport),
            }))),
            browser,
            force_unavailable: false,
        }
    }

    fn loaded(&self) -> Result<Arc<LoadedGoogle>, GoogleLoginError> {
        if self.force_unavailable {
            return Err(GoogleLoginError::Configuration(
                GoogleClientConfigError::MissingEnv,
            ));
        }
        let mut guard = self
            .loaded
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(loaded) = guard.as_ref() {
            return Ok(loaded.clone());
        }
        // The remembered absolute path (chosen by the dialog button) is
        // preferred; the legacy environment variable is only its fallback.
        // Nothing is cached before this point, and a failed load leaves the
        // guard None: a first login after the button setup retries here and
        // works in the same process without a restart. A successful load is
        // cached for the process; replacing it then asks for a restart.
        let config =
            GoogleClientConfig::load_configured().map_err(GoogleLoginError::Configuration)?;
        CLIENT_CONFIG_LOADED.store(true, Ordering::Relaxed);
        let transport: Arc<dyn GoogleHttpTransport> = Arc::new(
            GoogleHttpsTransport::new(GoogleHttpLimits::default())
                .map_err(GoogleLoginError::Transport)?,
        );
        let loaded = Arc::new(LoadedGoogle {
            oauth: GoogleOAuth::new(config, transport.clone(), self.browser.clone()),
            reader: GoogleCalendarReader::new(transport),
        });
        *guard = Some(loaded.clone());
        Ok(loaded)
    }

    /// The loaded client must be the one the stored tokens were issued for.
    /// Checked before any Calendar request: a mismatch sends nothing and
    /// requires a new sign-in.
    fn bound_reader_for(
        &self,
        tokens: &GoogleBoundTokens,
    ) -> Result<Arc<LoadedGoogle>, GoogleCalendarError> {
        let loaded = self
            .loaded()
            .map_err(|_| GoogleCalendarError::ConfigurationUnavailable)?;
        if loaded.oauth.client_id() != tokens.binding().client_id() {
            return Err(GoogleCalendarError::ClientBinding);
        }
        Ok(loaded)
    }
}

impl GoogleSync for GoogleAdapter {
    fn login(&self, cancel: &GoogleLoginCancel) -> Result<GoogleBoundTokens, GoogleLoginError> {
        self.loaded()?.oauth.login(cancel)
    }

    fn reauthorize(
        &self,
        expected_sub: &GoogleSub,
        previous: Option<&GoogleBoundTokens>,
        cancel: &GoogleLoginCancel,
    ) -> Result<GoogleBoundTokens, GoogleLoginError> {
        self.loaded()?.oauth.reauthorize(expected_sub, previous, cancel)
    }

    fn refresh(
        &self,
        previous: &GoogleBoundTokens,
    ) -> Result<GoogleBoundTokens, GoogleLoginError> {
        self.loaded()?.oauth.refresh(previous)
    }

    fn list_calendars(
        &self,
        tokens: &GoogleBoundTokens,
    ) -> Result<Vec<GoogleCalendar>, GoogleCalendarError> {
        let loaded = self.bound_reader_for(tokens)?;
        loaded.reader.list_calendars(tokens.tokens().access_token())
    }

    fn list_events(
        &self,
        tokens: &GoogleBoundTokens,
        calendar_id: &GoogleCalendarId,
        week: w_clock_calendar::CalendarWeek,
    ) -> Result<Vec<GoogleDatedInstance>, GoogleCalendarError> {
        let loaded = self.bound_reader_for(tokens)?;
        loaded
            .reader
            .list_events(tokens.tokens().access_token(), calendar_id, week)
    }
}

#[cfg(test)]
mod calendar_tests;
#[cfg(test)]
mod tests;
