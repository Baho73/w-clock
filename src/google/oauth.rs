//! Google OAuth 2.0 Desktop authorization with PKCE and a one-shot loopback
//! callback. This module owns only the login/refresh contract: it reads no
//! Calendar data, stores nothing and opens no UI.
//!
//! The authorization code is exchanged at the fixed Google token endpoint, and
//! the account `sub` is always read from the HTTPS UserInfo response with the
//! newly issued access token. An `id_token` returned by the token endpoint is
//! never decoded or trusted. Only the three read-only scopes below are asked
//! for; a token response missing any of them is rejected.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use url::form_urlencoded;
use url::Url;

use crate::calendar_sync::identity::{GoogleClientId, GoogleSub, GoogleTokenBinding};

use super::browser::{GoogleBrowser, GoogleBrowserError, SystemBrowser};
use super::calendar::{parse_retry_after, GoogleRetryAfter};
use super::callback::{CallbackError, CallbackServer, GoogleLoginCancel};
use super::config::GoogleClientConfig;
use super::http::{
    GoogleHttpError, GoogleHttpLimits, GoogleHttpRequest, GoogleHttpTransport, GoogleHttpsTransport,
};
use super::pkce::{random_urlsafe, Pkce};

/// Fixed authorization endpoint (the Desktop loopback flow).
pub const GOOGLE_AUTHORIZATION_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
/// Fixed OAuth token endpoint for code exchange and refresh.
pub const GOOGLE_TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
/// Fixed OpenID UserInfo endpoint used to verify the account `sub`.
pub const GOOGLE_USERINFO_ENDPOINT: &str = "https://openidconnect.googleapis.com/v1/userinfo";

pub const GOOGLE_SCOPE_OPENID: &str = "openid";
pub const GOOGLE_SCOPE_CALENDAR_LIST_READONLY: &str =
    "https://www.googleapis.com/auth/calendar.calendarlist.readonly";
pub const GOOGLE_SCOPE_CALENDAR_EVENTS_READONLY: &str =
    "https://www.googleapis.com/auth/calendar.events.readonly";

/// The exact requested scope set: openid plus the two read-only Calendar scopes.
pub const GOOGLE_SCOPES: [&str; 3] = [
    GOOGLE_SCOPE_OPENID,
    GOOGLE_SCOPE_CALENDAR_LIST_READONLY,
    GOOGLE_SCOPE_CALENDAR_EVENTS_READONLY,
];

/// How long the interactive loopback wait may last before `TimedOut`.
pub const GOOGLE_LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// 32 random bytes -> a 43-character URL-safe state / verifier.
pub const GOOGLE_STATE_BYTES: usize = 32;
const MAX_ACCESS_TOKEN_LIFETIME_SECS: u64 = 366 * 24 * 60 * 60;

/// Why stored Google tokens could not be validated when restored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoogleStoredTokenError {
    InvalidAccessToken,
    InvalidRefreshToken,
    InvalidLifetime,
    InvalidScopes,
    ExpiresAtOverflow,
}

impl fmt::Display for GoogleStoredTokenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidAccessToken => "stored Google access token is invalid",
            Self::InvalidRefreshToken => "stored Google refresh token is invalid",
            Self::InvalidLifetime => "stored Google token lifetime is invalid",
            Self::InvalidScopes => "stored Google scopes are not the required read-only set",
            Self::ExpiresAtOverflow => "stored Google token expiry cannot be represented",
        })
    }
}

impl std::error::Error for GoogleStoredTokenError {}

/// A validated OAuth token response. Debug never prints token values.
#[derive(Clone, PartialEq, Eq)]
pub struct GoogleTokenSet {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
    granted_scopes: Vec<String>,
    issued_at: SystemTime,
}

impl GoogleTokenSet {
    /// Rehydrate and validate tokens read from storage (T-004). Rejects
    /// malformed token values, a non-exact scope set, an impossible lifetime
    /// and a time/lifetime pair whose expiry cannot be represented.
    pub fn from_stored(
        access_token: String,
        refresh_token: Option<String>,
        expires_in: u64,
        granted_scopes: Vec<String>,
        issued_at: SystemTime,
    ) -> Result<Self, GoogleStoredTokenError> {
        if !valid_token_value(&access_token) {
            return Err(GoogleStoredTokenError::InvalidAccessToken);
        }
        if refresh_token
            .as_deref()
            .is_some_and(|token| !valid_token_value(token))
        {
            return Err(GoogleStoredTokenError::InvalidRefreshToken);
        }
        if expires_in == 0 || expires_in > MAX_ACCESS_TOKEN_LIFETIME_SECS {
            return Err(GoogleStoredTokenError::InvalidLifetime);
        }
        if !scopes_are_exact(&granted_scopes) {
            return Err(GoogleStoredTokenError::InvalidScopes);
        }
        if issued_at
            .checked_add(Duration::from_secs(expires_in))
            .is_none()
        {
            return Err(GoogleStoredTokenError::ExpiresAtOverflow);
        }
        Ok(Self {
            access_token,
            refresh_token,
            expires_in,
            granted_scopes,
            issued_at,
        })
    }

    /// Bearer access token; sensitive, never log it or place it in an error.
    pub fn access_token(&self) -> &str {
        &self.access_token
    }

    /// Refresh token, when Google issued or rotated one.
    pub fn refresh_token(&self) -> Option<&str> {
        self.refresh_token.as_deref()
    }

    /// Access-token lifetime in seconds as returned by Google.
    pub fn expires_in(&self) -> u64 {
        self.expires_in
    }

    /// Local time when this token set was received.
    pub fn issued_at(&self) -> SystemTime {
        self.issued_at
    }

    /// Local time at which the access token expires. Non-panicking even for
    /// an impossible stored pair: a validated set always yields `Some` from
    /// `checked_expires_at`; unrepresentable values stay at `issued_at`.
    pub fn expires_at(&self) -> SystemTime {
        self.checked_expires_at().unwrap_or(self.issued_at)
    }

    /// Checked expiry calculation for callers that distinguish an
    /// unrepresentable stored time from a real expiry.
    pub fn checked_expires_at(&self) -> Option<SystemTime> {
        self.issued_at
            .checked_add(Duration::from_secs(self.expires_in))
    }

    /// The validated granted scope set (exactly the three read-only scopes).
    pub fn granted_scopes(&self) -> &[String] {
        &self.granted_scopes
    }

    pub fn has_refresh_token(&self) -> bool {
        self.refresh_token.is_some()
    }
}

impl fmt::Debug for GoogleTokenSet {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleTokenSet")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_in", &self.expires_in)
            .field("granted_scope_count", &self.granted_scopes.len())
            .field("issued_at", &self.issued_at)
            .finish()
    }
}

/// Tokens bound to the exact OAuth client and verified Google `sub`.
#[derive(Clone, PartialEq, Eq)]
pub struct GoogleBoundTokens {
    binding: GoogleTokenBinding,
    tokens: GoogleTokenSet,
}

impl GoogleBoundTokens {
    pub fn new(binding: GoogleTokenBinding, tokens: GoogleTokenSet) -> Self {
        Self { binding, tokens }
    }

    pub fn binding(&self) -> &GoogleTokenBinding {
        &self.binding
    }

    pub fn tokens(&self) -> &GoogleTokenSet {
        &self.tokens
    }

    pub fn into_tokens(self) -> GoogleTokenSet {
        self.tokens
    }

    pub fn into_parts(self) -> (GoogleTokenBinding, GoogleTokenSet) {
        (self.binding, self.tokens)
    }
}

impl fmt::Debug for GoogleBoundTokens {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleBoundTokens")
            .field("binding", &self.binding)
            .field("tokens", &self.tokens)
            .finish()
    }
}

/// Every login failure is content-free: no code, token, login URL or body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoogleLoginError {
    Cancelled,
    TimedOut,
    StateMismatch,
    AccessDenied,
    InvalidCallback(super::callback::CallbackProblem),
    LoopbackUnavailable,
    Browser(GoogleBrowserError),
    RandomSourceUnavailable,
    Transport(GoogleHttpError),
    TokenEndpointStatus(u16),
    /// A transient token-endpoint refusal (429 or 5xx) with its optional
    /// Retry-After hint. Still a definitive answer that rotated nothing.
    TokenEndpointRetry {
        status: u16,
        retry_after: Option<GoogleRetryAfter>,
    },
    UserInfoEndpointStatus(u16),
    InvalidTokenResponse,
    InvalidUserInfoResponse,
    ScopeMismatch,
    MissingRefreshToken,
    AccountMismatch,
    PreviousTokenRejected,
    InvalidGrant,
    ClientRejected,
    /// The Desktop client configuration needed to talk to Google is absent or invalid.
    Configuration(super::config::GoogleClientConfigError),
    /// The verified tokens could not be stored in the local vault.
    Storage,
}

impl fmt::Display for GoogleLoginError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("Google sign-in was cancelled"),
            Self::TimedOut => formatter.write_str("Google sign-in timed out"),
            Self::StateMismatch => formatter.write_str("Google sign-in state did not match"),
            Self::AccessDenied => formatter.write_str("Google sign-in was declined"),
            Self::InvalidCallback(problem) => write!(formatter, "invalid Google callback: {problem}"),
            Self::LoopbackUnavailable => {
                formatter.write_str("the local Google callback listener is unavailable")
            }
            Self::Browser(error) => write!(formatter, "{error}"),
            Self::RandomSourceUnavailable => {
                formatter.write_str("the operating system random source is unavailable")
            }
            Self::Transport(error) => write!(formatter, "{error}"),
            Self::TokenEndpointStatus(status) => {
                write!(formatter, "Google token endpoint returned HTTP {status}")
            }
            Self::TokenEndpointRetry { status, .. } => {
                write!(formatter, "Google token endpoint temporarily returned HTTP {status}")
            }
            Self::UserInfoEndpointStatus(status) => {
                write!(formatter, "Google UserInfo returned HTTP {status}")
            }
            Self::InvalidTokenResponse => {
                formatter.write_str("Google returned an invalid token response")
            }
            Self::InvalidUserInfoResponse => {
                formatter.write_str("Google returned an invalid UserInfo response")
            }
            Self::ScopeMismatch => {
                formatter.write_str("Google did not grant exactly the required read-only scopes")
            }
            Self::MissingRefreshToken => {
                formatter.write_str("Google did not return a refresh token for this account")
            }
            Self::AccountMismatch => {
                formatter.write_str("Google signed in a different account than expected")
            }
            Self::PreviousTokenRejected => {
                formatter.write_str("the previous Google token belongs to another client or account")
            }
            Self::InvalidGrant => {
                formatter.write_str("Google authorization is no longer valid; sign in again")
            }
            Self::ClientRejected => {
                formatter.write_str("Google rejected this OAuth client")
            }
            Self::Configuration(error) => write!(formatter, "{error}"),
            Self::Storage => formatter.write_str("Google tokens could not be saved locally"),
        }
    }
}

impl std::error::Error for GoogleLoginError {}

/// What a failed background token refresh proves about the refresh token. A
/// confirmed token-endpoint refusal never rotates the token; an interrupted
/// exchange may already have done so and must never leave the old token usable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoogleRefreshFailure {
    /// A definitive token-endpoint answer without new tokens (429 or 5xx):
    /// nothing rotated, the previous token stays active.
    Temporary,
    /// invalid_grant, a rejected client or scope, or a missing refresh token:
    /// the user must sign in again.
    ReauthRequired,
    /// The request may have rotated the refresh token but its answer was lost
    /// (transport error, timeout, malformed 200, panic): the old token is burnt.
    ResultLost,
}

impl GoogleLoginError {
    /// Classify a failed `refresh` by what is proven about rotation. Only a
    /// definitive non-success token-endpoint answer (429 or any 5xx) is a
    /// proven temporary refusal; a timeout, transport error or malformed 200
    /// is `ResultLost`, because Google may already have rotated the token.
    pub fn refresh_failure(&self) -> GoogleRefreshFailure {
        match self {
            Self::InvalidGrant
            | Self::ClientRejected
            | Self::ScopeMismatch
            | Self::MissingRefreshToken
            | Self::PreviousTokenRejected
            | Self::Configuration(_) => GoogleRefreshFailure::ReauthRequired,
            Self::TokenEndpointStatus(status)
                if *status == 429 || (500..=599).contains(status) =>
            {
                GoogleRefreshFailure::Temporary
            }
            Self::TokenEndpointStatus(_) => GoogleRefreshFailure::ReauthRequired,
            Self::TokenEndpointRetry { .. } => GoogleRefreshFailure::Temporary,
            Self::Transport(_) | Self::InvalidTokenResponse => GoogleRefreshFailure::ResultLost,
            _ => GoogleRefreshFailure::ResultLost,
        }
    }

    /// The server's Retry-After hint of a transient token-endpoint refusal,
    /// when one was sent (only the `TokenEndpointRetry` answer carries it).
    pub fn retry_after(&self) -> Option<GoogleRetryAfter> {
        match self {
            Self::TokenEndpointRetry { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

/// Interactive Google OAuth client: typed configuration plus injectable
/// transport and browser. Constructing it does not open a browser or a socket.
pub struct GoogleOAuth {
    config: GoogleClientConfig,
    transport: Arc<dyn GoogleHttpTransport>,
    browser: Arc<dyn GoogleBrowser>,
    login_timeout: Duration,
}

impl GoogleOAuth {
    pub fn new(
        config: GoogleClientConfig,
        transport: Arc<dyn GoogleHttpTransport>,
        browser: Arc<dyn GoogleBrowser>,
    ) -> Self {
        Self {
            config,
            transport,
            browser,
            login_timeout: GOOGLE_LOGIN_TIMEOUT,
        }
    }

    /// Production wiring: the locked HTTPS transport and ShellExecuteW browser.
    pub fn new_system(config: GoogleClientConfig) -> Result<Self, GoogleLoginError> {
        let transport = GoogleHttpsTransport::new(GoogleHttpLimits::default())
            .map_err(GoogleLoginError::Transport)?;
        Ok(Self::new(
            config,
            Arc::new(transport),
            Arc::new(SystemBrowser),
        ))
    }

    /// Override the interactive callback wait (tests and controlled callers).
    pub fn with_login_timeout(mut self, timeout: Duration) -> Self {
        self.login_timeout = timeout;
        self
    }

    pub fn client_id(&self) -> &GoogleClientId {
        self.config.client_id()
    }

    /// First login of an account: the token response must contain a refresh
    /// token. The returned binding is `client_id + verified sub`.
    pub fn login(&self, cancel: &GoogleLoginCancel) -> Result<GoogleBoundTokens, GoogleLoginError> {
        self.authorize(None, None, cancel)
    }

    /// Repeat login of an existing account. The verified `sub` must equal
    /// `expected_sub`. If Google omits a new refresh token, the previous token
    /// is inherited only when its binding is exactly this client and this sub.
    pub fn reauthorize(
        &self,
        expected_sub: &GoogleSub,
        previous: Option<&GoogleBoundTokens>,
        cancel: &GoogleLoginCancel,
    ) -> Result<GoogleBoundTokens, GoogleLoginError> {
        self.authorize(Some(expected_sub), previous, cancel)
    }

    fn authorize(
        &self,
        expected_sub: Option<&GoogleSub>,
        previous: Option<&GoogleBoundTokens>,
        cancel: &GoogleLoginCancel,
    ) -> Result<GoogleBoundTokens, GoogleLoginError> {
        if cancel.is_cancelled() {
            return Err(GoogleLoginError::Cancelled);
        }
        let server = CallbackServer::bind().map_err(|_| GoogleLoginError::LoopbackUnavailable)?;
        let redirect_uri = server.redirect_uri().to_owned();
        let pkce = Pkce::generate().map_err(|_| GoogleLoginError::RandomSourceUnavailable)?;
        let state = random_urlsafe(GOOGLE_STATE_BYTES)
            .map_err(|_| GoogleLoginError::RandomSourceUnavailable)?;
        let authorization_url =
            build_authorization_url(&self.config, &redirect_uri, &state, &pkce.challenge);
        if cancel.is_cancelled() {
            return Err(GoogleLoginError::Cancelled);
        }
        self.browser
            .open(authorization_url.as_str())
            .map_err(GoogleLoginError::Browser)?;
        let code = server
            .wait(&state, cancel, self.login_timeout)
            .map_err(map_callback_error)?;
        if cancel.is_cancelled() {
            return Err(GoogleLoginError::Cancelled);
        }
        let mut tokens = self.exchange_code(&code, &pkce.verifier, &redirect_uri)?;
        if cancel.is_cancelled() {
            return Err(GoogleLoginError::Cancelled);
        }
        let verified_sub = self.verified_sub(&tokens)?;
        if cancel.is_cancelled() {
            return Err(GoogleLoginError::Cancelled);
        }
        if let Some(expected) = expected_sub {
            if expected != &verified_sub {
                return Err(GoogleLoginError::AccountMismatch);
            }
        }
        let binding = GoogleTokenBinding::new(self.config.client_id().clone(), verified_sub);
        if let Some(previous) = previous {
            if previous.binding() != &binding {
                return Err(GoogleLoginError::PreviousTokenRejected);
            }
            validate_scopes(previous.tokens().granted_scopes())?;
            if tokens.refresh_token().is_none() {
                let inherited = previous
                    .tokens()
                    .refresh_token()
                    .filter(|token| valid_token_value(token))
                    .ok_or(GoogleLoginError::MissingRefreshToken)?;
                tokens.refresh_token = Some(inherited.to_owned());
            }
        }
        if tokens.refresh_token().is_none() {
            return Err(GoogleLoginError::MissingRefreshToken);
        }
        Ok(GoogleBoundTokens::new(binding, tokens))
    }

    /// Exchange a refresh token, keeping the old refresh token when the
    /// response omits a new one, and accepting a rotated value when present.
    pub fn refresh(
        &self,
        previous: &GoogleBoundTokens,
    ) -> Result<GoogleBoundTokens, GoogleLoginError> {
        let binding = previous.binding();
        if binding.client_id() != self.config.client_id() {
            return Err(GoogleLoginError::PreviousTokenRejected);
        }
        validate_scopes(previous.tokens().granted_scopes())?;
        let refresh_token = previous
            .tokens()
            .refresh_token()
            .filter(|token| valid_token_value(token))
            .ok_or(GoogleLoginError::MissingRefreshToken)?;
        let body = form_body(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", self.config.client_id().as_str()),
            ("client_secret", self.config.client_secret()),
        ]);
        let request = GoogleHttpRequest::post(fixed_endpoint(GOOGLE_TOKEN_ENDPOINT))
            .with_header("Content-Type", "application/x-www-form-urlencoded")
            .with_header("Accept", "application/json")
            .with_body(body);
        let response = self
            .transport
            .send(&request)
            .map_err(GoogleLoginError::Transport)?;
        if response.status != 200 {
            return Err(classify_token_error(
                response.status,
                &response.body,
                parse_retry_after(response.retry_after.as_deref()),
            ));
        }
        let mut fresh = parse_token_set(&response.body, Some(previous.tokens().granted_scopes()))?;
        if fresh.refresh_token.is_none() {
            fresh.refresh_token = Some(refresh_token.to_owned());
        }
        Ok(GoogleBoundTokens::new(binding.clone(), fresh))
    }

    fn exchange_code(
        &self,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
    ) -> Result<GoogleTokenSet, GoogleLoginError> {
        let body = form_body(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", self.config.client_id().as_str()),
            ("client_secret", self.config.client_secret()),
            ("redirect_uri", redirect_uri),
            ("code_verifier", code_verifier),
        ]);
        let request = GoogleHttpRequest::post(fixed_endpoint(GOOGLE_TOKEN_ENDPOINT))
            .with_header("Content-Type", "application/x-www-form-urlencoded")
            .with_header("Accept", "application/json")
            .with_body(body);
        let response = self
            .transport
            .send(&request)
            .map_err(GoogleLoginError::Transport)?;
        if response.status != 200 {
            return Err(classify_token_error(
                response.status,
                &response.body,
                parse_retry_after(response.retry_after.as_deref()),
            ));
        }
        parse_token_set(&response.body, None)
    }

    fn verified_sub(&self, tokens: &GoogleTokenSet) -> Result<GoogleSub, GoogleLoginError> {
        let request = GoogleHttpRequest::get(fixed_endpoint(GOOGLE_USERINFO_ENDPOINT))
            .with_header("Authorization", format!("Bearer {}", tokens.access_token()))
            .with_header("Accept", "application/json");
        let response = self
            .transport
            .send(&request)
            .map_err(GoogleLoginError::Transport)?;
        if response.status != 200 {
            return Err(GoogleLoginError::UserInfoEndpointStatus(response.status));
        }
        let value: serde_json::Value =
            serde_json::from_slice(&response.body).map_err(|_| GoogleLoginError::InvalidUserInfoResponse)?;
        let sub = value
            .get("sub")
            .and_then(|value| value.as_str())
            .ok_or(GoogleLoginError::InvalidUserInfoResponse)?;
        GoogleSub::new(sub).map_err(|_| GoogleLoginError::InvalidUserInfoResponse)
    }
}

fn fixed_endpoint(value: &str) -> Url {
    Url::parse(value).expect("the Google endpoints are compile-time HTTPS URLs")
}

fn build_authorization_url(
    config: &GoogleClientConfig,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
) -> Url {
    let scope = GOOGLE_SCOPES.join(" ");
    let mut authorization_url = fixed_endpoint(GOOGLE_AUTHORIZATION_ENDPOINT);
    authorization_url
        .query_pairs_mut()
        .append_pair("client_id", config.client_id().as_str())
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", &scope)
        .append_pair("state", state)
        .append_pair("code_challenge", code_challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent");
    authorization_url
}

fn form_body(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (name, value) in pairs {
        serializer.append_pair(name, value);
    }
    serializer.finish().into_bytes()
}

fn scopes_are_exact(granted: &[String]) -> bool {
    if granted.len() != GOOGLE_SCOPES.len() {
        return false;
    }
    GOOGLE_SCOPES.iter().all(|required| {
        granted
            .iter()
            .filter(|scope| scope.as_str() == *required)
            .count()
            == 1
    })
}

fn validate_scopes(granted: &[String]) -> Result<(), GoogleLoginError> {
    if scopes_are_exact(granted) {
        Ok(())
    } else {
        Err(GoogleLoginError::ScopeMismatch)
    }
}

fn valid_token_value(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte > 0x20 && byte < 0x7f)
}

#[derive(Deserialize)]
struct RawTokenResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
}

fn parse_token_set(
    body: &[u8],
    scope_fallback: Option<&[String]>,
) -> Result<GoogleTokenSet, GoogleLoginError> {
    let raw: RawTokenResponse =
        serde_json::from_slice(body).map_err(|_| GoogleLoginError::InvalidTokenResponse)?;
    let access_token = raw
        .access_token
        .filter(|token| valid_token_value(token))
        .ok_or(GoogleLoginError::InvalidTokenResponse)?;
    let expires_in = raw
        .expires_in
        .ok_or(GoogleLoginError::InvalidTokenResponse)?;
    if expires_in == 0 || expires_in > MAX_ACCESS_TOKEN_LIFETIME_SECS {
        return Err(GoogleLoginError::InvalidTokenResponse);
    }
    match raw.token_type.as_deref() {
        Some(token_type) if token_type.eq_ignore_ascii_case("bearer") => {}
        _ => return Err(GoogleLoginError::InvalidTokenResponse),
    }
    let refresh_token = match raw.refresh_token {
        None => None,
        Some(token) if token.is_empty() => None,
        Some(token) if valid_token_value(&token) => Some(token),
        Some(_) => return Err(GoogleLoginError::InvalidTokenResponse),
    };
    let granted_scopes = match raw.scope {
        Some(scope) => {
            let parsed: Vec<String> = scope.split_whitespace().map(str::to_owned).collect();
            validate_scopes(&parsed)?;
            parsed
        }
        None => match scope_fallback {
            Some(previous) => {
                validate_scopes(previous)?;
                previous.to_vec()
            }
            None => return Err(GoogleLoginError::ScopeMismatch),
        },
    };
    Ok(GoogleTokenSet {
        access_token,
        refresh_token,
        expires_in,
        granted_scopes,
        issued_at: SystemTime::now(),
    })
}

fn classify_token_error(
    status: u16,
    body: &[u8],
    retry_after: Option<GoogleRetryAfter>,
) -> GoogleLoginError {
    let code = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(|error| error.as_str())
                .map(str::to_owned)
        });
    match code.as_deref() {
        Some("invalid_grant") => GoogleLoginError::InvalidGrant,
        Some("invalid_client") | Some("unauthorized_client") => GoogleLoginError::ClientRejected,
        Some("invalid_scope") => GoogleLoginError::ScopeMismatch,
        _ if status == 429 || (500..=599).contains(&status) => {
            GoogleLoginError::TokenEndpointRetry { status, retry_after }
        }
        _ => GoogleLoginError::TokenEndpointStatus(status),
    }
}

fn map_callback_error(error: CallbackError) -> GoogleLoginError {
    match error {
        CallbackError::TimedOut => GoogleLoginError::TimedOut,
        CallbackError::Cancelled => GoogleLoginError::Cancelled,
        CallbackError::StateMismatch => GoogleLoginError::StateMismatch,
        CallbackError::Denied => GoogleLoginError::AccessDenied,
        CallbackError::BadRequest(problem) => GoogleLoginError::InvalidCallback(problem),
        CallbackError::Io => GoogleLoginError::LoopbackUnavailable,
    }
}

