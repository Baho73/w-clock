//! T-002 flow tests. The browser and every HTTPS exchange are fakes; only the
//! loopback callback listener is real because that is the feature under test.

use super::pkce::Pkce;
use super::*;
use crate::calendar_sync::identity::{GoogleClientId, GoogleSub, GoogleTokenBinding};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use url::Url;

const CLIENT_ID: &str = "client-A.apps.googleusercontent.com";
const CLIENT_SECRET: &str = "secret-A";

fn client_config() -> GoogleClientConfig {
    let json = serde_json::json!({
        "installed": {
            "client_id": CLIENT_ID,
            "client_secret": CLIENT_SECRET,
            "auth_uri": "https://evil.example/auth",
            "token_uri": "https://evil.example/token"
        }
    })
    .to_string();
    GoogleClientConfig::from_json_str(&json).unwrap()
}

fn scope_string() -> String {
    GOOGLE_SCOPES.join(" ")
}

fn token_body(access: &str, refresh: Option<&str>, scope: Option<&str>) -> String {
    let mut value = serde_json::json!({
        "access_token": access,
        "expires_in": 3600,
        "token_type": "Bearer"
    });
    if let Some(refresh) = refresh {
        value["refresh_token"] = serde_json::json!(refresh);
    }
    if let Some(scope) = scope {
        value["scope"] = serde_json::json!(scope);
    }
    value.to_string()
}

fn token_ok(access: &str, refresh: Option<&str>) -> GoogleHttpResponse {
    GoogleHttpResponse::new(200, token_body(access, refresh, Some(&scope_string())))
}

fn userinfo_ok(sub: &str) -> GoogleHttpResponse {
    GoogleHttpResponse::new(
        200,
        serde_json::json!({"sub": sub, "email": "ignored@example.test"}).to_string(),
    )
}

fn bound_tokens(client: &str, sub: &str, refresh: Option<&str>) -> GoogleBoundTokens {
    let binding = GoogleTokenBinding::new(
        GoogleClientId::new(client).unwrap(),
        GoogleSub::new(sub).unwrap(),
    );
    let scopes = GOOGLE_SCOPES.iter().map(|scope| scope.to_string()).collect();
    let tokens = GoogleTokenSet::from_stored(
        "old-access".to_string(),
        refresh.map(str::to_owned),
        3600,
        scopes,
        SystemTime::now(),
    )
    .unwrap();
    GoogleBoundTokens::new(binding, tokens)
}

fn form_map(body: &[u8]) -> BTreeMap<String, String> {
    url::form_urlencoded::parse(body)
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect()
}

fn auth_query(auth_url: &str) -> BTreeMap<String, String> {
    Url::parse(auth_url)
        .unwrap()
        .query_pairs()
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect()
}

struct FakeTransport {
    responses: Mutex<VecDeque<Result<GoogleHttpResponse, GoogleHttpError>>>,
    requests: Mutex<Vec<GoogleHttpRequest>>,
}

impl FakeTransport {
    fn new(
        responses: Vec<Result<GoogleHttpResponse, GoogleHttpError>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<GoogleHttpRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl GoogleHttpTransport for FakeTransport {
    fn send(&self, request: &GoogleHttpRequest) -> Result<GoogleHttpResponse, GoogleHttpError> {
        self.requests.lock().unwrap().push(request.clone());
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected Google HTTP request")
    }
}

#[derive(Clone)]
enum BrowserReply {
    Code(String),
    Denied(String),
    WrongState,
}

struct FakeBrowser {
    reply: Option<BrowserReply>,
    auth_urls: Mutex<Vec<String>>,
    handles: Mutex<Vec<JoinHandle<()>>>,
}

impl FakeBrowser {
    fn new(reply: BrowserReply) -> Arc<Self> {
        Arc::new(Self {
            reply: Some(reply),
            auth_urls: Mutex::new(Vec::new()),
            handles: Mutex::new(Vec::new()),
        })
    }

    fn silent() -> Arc<Self> {
        Arc::new(Self {
            reply: None,
            auth_urls: Mutex::new(Vec::new()),
            handles: Mutex::new(Vec::new()),
        })
    }

    fn urls(&self) -> Vec<String> {
        self.auth_urls.lock().unwrap().clone()
    }

    fn join(&self) {
        let handles = std::mem::take(&mut *self.handles.lock().unwrap());
        for handle in handles {
            handle.join().unwrap();
        }
    }
}

impl GoogleBrowser for FakeBrowser {
    fn open(&self, url: &str) -> Result<(), GoogleBrowserError> {
        self.auth_urls.lock().unwrap().push(url.to_owned());
        if let Some(reply) = self.reply.clone() {
            let url = url.to_owned();
            let handle = thread::spawn(move || answer_callback(&url, reply));
            self.handles.lock().unwrap().push(handle);
        }
        Ok(())
    }
}

fn answer_callback(auth_url: &str, reply: BrowserReply) {
    let parsed = Url::parse(auth_url).unwrap();
    let mut query = parsed.query_pairs();
    let redirect_uri = query
        .find(|(name, _)| name == "redirect_uri")
        .unwrap()
        .1
        .into_owned();
    let state = Url::parse(auth_url)
        .unwrap()
        .query_pairs()
        .find(|(name, _)| name == "state")
        .unwrap()
        .1
        .into_owned();
    let mut callback = Url::parse(&redirect_uri).unwrap();
    match reply {
        BrowserReply::Code(code) => {
            callback
                .query_pairs_mut()
                .append_pair("code", &code)
                .append_pair("state", &state)
                .append_pair("scope", &scope_string())
                .append_pair("authuser", "0");
        }
        BrowserReply::Denied(error) => {
            callback
                .query_pairs_mut()
                .append_pair("error", &error)
                .append_pair("error_description", "denied in the test")
                .append_pair("state", &state);
        }
        BrowserReply::WrongState => {
            callback
                .query_pairs_mut()
                .append_pair("code", "code-with-wrong-state")
                .append_pair("state", &format!("{state}-not-this-flow"));
        }
    }
    let target = format!(
        "{}?{}",
        callback.path(),
        callback.query().unwrap_or_default()
    );
    let port = callback.port().unwrap();
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .write_all(
            format!(
                "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
}

fn make_oauth(
    transport: Arc<FakeTransport>,
    browser: Arc<FakeBrowser>,
) -> GoogleOAuth {
    GoogleOAuth::new(client_config(), transport, browser).with_login_timeout(Duration::from_secs(3))
}

#[test]
fn full_login_uses_pkce_exchanges_code_and_verifies_sub_via_userinfo() {
    let token = GoogleHttpResponse::new(
        200,
        serde_json::json!({
            "access_token": "access-1",
            "refresh_token": "refresh-1",
            "expires_in": 3600,
            "token_type": "Bearer",
            "scope": scope_string(),
            "id_token": "header.eyJzdWIiOiJVTlRSUlVTVEVEIn0.signature"
        })
        .to_string(),
    );
    let transport = FakeTransport::new(vec![Ok(token), Ok(userinfo_ok("google-sub-1"))]);
    let browser = FakeBrowser::new(BrowserReply::Code("auth-code-1".into()));
    let oauth = make_oauth(transport.clone(), browser.clone());
    let result = oauth.login(&GoogleLoginCancel::new()).unwrap();
    browser.join();

    assert_eq!(result.binding().client_id().as_str(), CLIENT_ID);
    assert_eq!(result.binding().sub().as_str(), "google-sub-1");
    assert_eq!(result.tokens().access_token(), "access-1");
    assert_eq!(result.tokens().refresh_token(), Some("refresh-1"));
    assert_eq!(result.tokens().expires_in(), 3600);
    assert_eq!(
        result.tokens().granted_scopes(),
        GOOGLE_SCOPES.map(str::to_owned).as_slice()
    );
    let debug = format!("{result:?}");
    assert!(!debug.contains("access-1"));
    assert!(!debug.contains("refresh-1"));

    let urls = browser.urls();
    assert_eq!(urls.len(), 1);
    let auth = Url::parse(&urls[0]).unwrap();
    assert_eq!(auth.scheme(), "https");
    assert_eq!(auth.host_str(), Some("accounts.google.com"));
    assert_eq!(auth.path(), "/o/oauth2/v2/auth");
    let query = auth_query(&urls[0]);
    assert_eq!(query.len(), 9);
    assert_eq!(query["client_id"], CLIENT_ID);
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["access_type"], "offline");
    assert_eq!(query["prompt"], "consent");
    assert_eq!(query["scope"].split_whitespace().collect::<Vec<_>>(), GOOGLE_SCOPES);
    assert_eq!(query["state"].len(), 43);
    assert_eq!(query["code_challenge"].len(), 43);
    let redirect = Url::parse(&query["redirect_uri"]).unwrap();
    assert_eq!(redirect.scheme(), "http");
    assert_eq!(redirect.host_str(), Some("127.0.0.1"));
    assert!(redirect.port().is_some());
    assert_eq!(redirect.path(), "/callback");

    let requests = transport.requests();
    assert_eq!(requests.len(), 2);
    let token_request = &requests[0];
    assert_eq!(token_request.method(), GoogleHttpMethod::Post);
    assert_eq!(token_request.url().host_str(), Some("oauth2.googleapis.com"));
    assert_eq!(token_request.url().path(), "/token");
    assert_eq!(
        token_request.header("Content-Type"),
        Some("application/x-www-form-urlencoded")
    );
    let form = form_map(token_request.body());
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["code"], "auth-code-1");
    assert_eq!(form["client_id"], CLIENT_ID);
    assert_eq!(form["client_secret"], CLIENT_SECRET);
    assert_eq!(form["redirect_uri"], query["redirect_uri"]);
    assert_eq!(form["code_verifier"].len(), 43);
    assert_eq!(
        Pkce::challenge_for(&form["code_verifier"]),
        query["code_challenge"]
    );

    let userinfo_request = &requests[1];
    assert_eq!(userinfo_request.method(), GoogleHttpMethod::Get);
    assert_eq!(
        userinfo_request.url().host_str(),
        Some("openidconnect.googleapis.com")
    );
    assert_eq!(userinfo_request.url().path(), "/v1/userinfo");
    assert_eq!(
        userinfo_request.header("Authorization"),
        Some("Bearer access-1")
    );
    assert!(userinfo_request.body().is_empty());
}

#[test]
fn access_denied_and_wrong_state_never_reach_the_token_endpoint() {
    let transport = FakeTransport::new(Vec::new());
    let browser = FakeBrowser::new(BrowserReply::Denied("access_denied".into()));
    let oauth = make_oauth(transport.clone(), browser.clone());
    assert_eq!(
        oauth.login(&GoogleLoginCancel::new()),
        Err(GoogleLoginError::AccessDenied)
    );
    browser.join();
    assert!(transport.requests().is_empty());

    let transport = FakeTransport::new(Vec::new());
    let browser = FakeBrowser::new(BrowserReply::WrongState);
    let oauth = make_oauth(transport.clone(), browser.clone());
    assert_eq!(
        oauth.login(&GoogleLoginCancel::new()),
        Err(GoogleLoginError::StateMismatch)
    );
    browser.join();
    assert!(transport.requests().is_empty());
}

#[test]
fn first_login_without_a_refresh_token_returns_no_savable_result() {
    let transport = FakeTransport::new(vec![
        Ok(token_ok("access-no-refresh", None)),
        Ok(userinfo_ok("google-sub-1")),
    ]);
    let browser = FakeBrowser::new(BrowserReply::Code("auth-code-1".into()));
    let oauth = make_oauth(transport.clone(), browser.clone());
    assert_eq!(
        oauth.login(&GoogleLoginCancel::new()),
        Err(GoogleLoginError::MissingRefreshToken)
    );
    browser.join();
}

#[test]
fn reauthorize_requires_the_expected_sub_and_rejects_foreign_previous_tokens() {
    // The verified sub is different from the expected one.
    let transport = FakeTransport::new(vec![
        Ok(token_ok("access-2", Some("refresh-2"))),
        Ok(userinfo_ok("google-sub-other")),
    ]);
    let browser = FakeBrowser::new(BrowserReply::Code("auth-code-2".into()));
    let oauth_client = make_oauth(transport.clone(), browser.clone());
    let expected = GoogleSub::new("google-sub-1").unwrap();
    assert_eq!(
        oauth_client.reauthorize(&expected, None, &GoogleLoginCancel::new()),
        Err(GoogleLoginError::AccountMismatch)
    );
    browser.join();

    // The previous refresh token belongs to another Google account.
    let previous_other_sub = bound_tokens(CLIENT_ID, "google-sub-other", Some("old-refresh"));
    let transport = FakeTransport::new(vec![
        Ok(token_ok("access-3", Some("refresh-3"))),
        Ok(userinfo_ok("google-sub-1")),
    ]);
    let browser = FakeBrowser::new(BrowserReply::Code("auth-code-3".into()));
    let oauth_client = make_oauth(transport, browser.clone());
    assert_eq!(
        oauth_client.reauthorize(&expected, Some(&previous_other_sub), &GoogleLoginCancel::new()),
        Err(GoogleLoginError::PreviousTokenRejected)
    );
    browser.join();

    // The previous refresh token was issued to another OAuth client.
    let previous_other_client = bound_tokens("client-B.apps.googleusercontent.com", "google-sub-1", Some("old-refresh"));
    let transport = FakeTransport::new(vec![
        Ok(token_ok("access-4", Some("refresh-4"))),
        Ok(userinfo_ok("google-sub-1")),
    ]);
    let browser = FakeBrowser::new(BrowserReply::Code("auth-code-4".into()));
    let oauth_client = make_oauth(transport, browser.clone());
    assert_eq!(
        oauth_client.reauthorize(&expected, Some(&previous_other_client), &GoogleLoginCancel::new()),
        Err(GoogleLoginError::PreviousTokenRejected)
    );
    browser.join();
}

#[test]
fn reauthorize_keeps_previous_refresh_token_only_for_same_client_and_sub() {
    let previous = bound_tokens(CLIENT_ID, "google-sub-1", Some("old-refresh"));
    let transport = FakeTransport::new(vec![
        Ok(token_ok("access-new", None)),
        Ok(userinfo_ok("google-sub-1")),
    ]);
    let browser = FakeBrowser::new(BrowserReply::Code("auth-code-5".into()));
    let oauth_client = make_oauth(transport, browser.clone());
    let expected = GoogleSub::new("google-sub-1").unwrap();
    let result = oauth_client
        .reauthorize(&expected, Some(&previous), &GoogleLoginCancel::new())
        .unwrap();
    browser.join();
    assert_eq!(result.tokens().access_token(), "access-new");
    assert_eq!(result.tokens().refresh_token(), Some("old-refresh"));
    assert_eq!(result.binding(), previous.binding());
}

#[test]
fn refresh_keeps_the_active_refresh_token_when_the_response_omits_it() {
    let previous = bound_tokens(CLIENT_ID, "google-sub-1", Some("old-refresh"));
    let transport = FakeTransport::new(vec![Ok(token_ok("access-refreshed", None))]);
    let browser = FakeBrowser::new(BrowserReply::Code("unused".into()));
    let oauth_client = make_oauth(transport.clone(), browser.clone());
    let result = oauth_client.refresh(&previous).unwrap();
    assert_eq!(result.tokens().access_token(), "access-refreshed");
    assert_eq!(result.tokens().refresh_token(), Some("old-refresh"));
    assert_eq!(result.binding(), previous.binding());
    let requests = transport.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method(), GoogleHttpMethod::Post);
    assert_eq!(requests[0].url().host_str(), Some("oauth2.googleapis.com"));
    let form = form_map(requests[0].body());
    assert_eq!(form["grant_type"], "refresh_token");
    assert_eq!(form["refresh_token"], "old-refresh");
    assert_eq!(form["client_id"], CLIENT_ID);
    assert_eq!(form["client_secret"], CLIENT_SECRET);
    assert!(!form.contains_key("code_verifier"));
    assert!(browser.urls().is_empty(), "refresh must never open a browser");
}

#[test]
fn refresh_rotates_the_refresh_token_when_google_returns_a_new_one() {
    let previous = bound_tokens(CLIENT_ID, "google-sub-1", Some("old-refresh"));
    let mut response = token_ok("access-rotated", Some("new-refresh"));
    // The refresh response may omit scope; the previous granted set is kept.
    response.body = token_body("access-rotated", Some("new-refresh"), None).into_bytes();
    let transport = FakeTransport::new(vec![Ok(response)]);
    let browser = FakeBrowser::new(BrowserReply::Code("unused".into()));
    let oauth_client = make_oauth(transport, browser);
    let result = oauth_client.refresh(&previous).unwrap();
    assert_eq!(result.tokens().refresh_token(), Some("new-refresh"));
    assert_eq!(result.tokens().granted_scopes(), previous.tokens().granted_scopes());
}

#[test]
fn refresh_rejects_another_client_or_missing_refresh_before_any_request() {
    let previous = bound_tokens("client-B.apps.googleusercontent.com", "google-sub-1", Some("old-refresh"));
    let transport = FakeTransport::new(Vec::new());
    let browser = FakeBrowser::new(BrowserReply::Code("unused".into()));
    let oauth_client = make_oauth(transport.clone(), browser.clone());
    assert_eq!(
        oauth_client.refresh(&previous),
        Err(GoogleLoginError::PreviousTokenRejected)
    );
    assert!(transport.requests().is_empty());

    let previous = bound_tokens(CLIENT_ID, "google-sub-1", None);
    let transport = FakeTransport::new(Vec::new());
    let oauth_client = make_oauth(transport.clone(), browser.clone());
    assert_eq!(
        oauth_client.refresh(&previous),
        Err(GoogleLoginError::MissingRefreshToken)
    );
    assert!(transport.requests().is_empty());
}

#[test]
fn refresh_reports_invalid_grant_and_rejects_a_scope_loss() {
    let previous = bound_tokens(CLIENT_ID, "google-sub-1", Some("old-refresh"));
    let error_body = serde_json::json!({
        "error": "invalid_grant",
        "error_description": "SENSITIVE_DESCRIPTION"
    })
    .to_string();
    let transport = FakeTransport::new(vec![Ok(GoogleHttpResponse::new(400, error_body))]);
    let browser = FakeBrowser::new(BrowserReply::Code("unused".into()));
    let oauth_client = make_oauth(transport, browser.clone());
    let error = oauth_client.refresh(&previous).unwrap_err();
    assert_eq!(error, GoogleLoginError::InvalidGrant);
    let diagnostic = format!("{error:?} {error}");
    assert!(!diagnostic.contains("SENSITIVE_DESCRIPTION"));
    assert!(!diagnostic.contains("old-refresh"));
    assert!(!diagnostic.contains("oauth2.googleapis.com"));

    let transport = FakeTransport::new(vec![Ok(GoogleHttpResponse::new(
        200,
        token_body("access-narrow", None, Some(GOOGLE_SCOPE_OPENID)),
    ))]);
    let oauth_client = make_oauth(transport, browser);
    assert_eq!(
        oauth_client.refresh(&previous),
        Err(GoogleLoginError::ScopeMismatch)
    );
}

#[test]
fn token_and_userinfo_responses_must_have_exact_scopes_and_a_sub() {
    for scope in [None, Some(GOOGLE_SCOPE_OPENID)] {
        let transport = FakeTransport::new(vec![Ok(GoogleHttpResponse::new(
            200,
            token_body("access-narrow", Some("refresh"), scope),
        ))]);
        let browser = FakeBrowser::new(BrowserReply::Code("auth-code-scope".into()));
        let oauth_client = make_oauth(transport.clone(), browser.clone());
        assert_eq!(
            oauth_client.login(&GoogleLoginCancel::new()),
            Err(GoogleLoginError::ScopeMismatch)
        );
        browser.join();
        assert_eq!(transport.requests().len(), 1);
    }

    let extra = format!("{} https://www.googleapis.com/auth/calendar", scope_string());
    let transport = FakeTransport::new(vec![Ok(GoogleHttpResponse::new(
        200,
        token_body("access-wide", Some("refresh"), Some(&extra)),
    ))]);
    let browser = FakeBrowser::new(BrowserReply::Code("auth-code-wide".into()));
    let oauth_client = make_oauth(transport, browser.clone());
    assert_eq!(
        oauth_client.login(&GoogleLoginCancel::new()),
        Err(GoogleLoginError::ScopeMismatch)
    );
    browser.join();

    let transport = FakeTransport::new(vec![
        Ok(token_ok("access-no-sub", Some("refresh"))),
        Ok(GoogleHttpResponse::new(200, "{\"email\":\"x\"}")),
    ]);
    let oauth_client = make_oauth(transport, browser.clone());
    assert_eq!(
        oauth_client.login(&GoogleLoginCancel::new()),
        Err(GoogleLoginError::InvalidUserInfoResponse)
    );
    browser.join();
}

#[test]
fn failed_token_endpoint_diagnostics_are_content_free() {
    let body = serde_json::json!({
        "error": "invalid_grant",
        "error_description": "SENSITIVE_TOKEN_BODY"
    })
    .to_string();
    let transport = FakeTransport::new(vec![Ok(GoogleHttpResponse::new(400, body))]);
    let browser = FakeBrowser::new(BrowserReply::Code("auth-code-SECRET".into()));
    let oauth_client = make_oauth(transport, browser.clone());
    let error = oauth_client.login(&GoogleLoginCancel::new()).unwrap_err();
    browser.join();
    assert_eq!(error, GoogleLoginError::InvalidGrant);
    let diagnostic = format!("{error:?} {error}");
    assert!(!diagnostic.contains("SENSITIVE_TOKEN_BODY"));
    assert!(!diagnostic.contains("auth-code-SECRET"));
    assert!(!diagnostic.contains("accounts.google.com"));
    assert!(!diagnostic.contains("oauth2.googleapis.com"));
    let auth_url = browser.urls().pop().unwrap();
    assert!(!diagnostic.contains(&auth_url));
    assert!(!diagnostic.contains("client_secret"));
}

#[test]
fn timeout_and_cancellation_stop_before_any_token_request() {
    let transport = FakeTransport::new(Vec::new());
    let browser = FakeBrowser::new(BrowserReply::Code("unused".into()));
    let oauth_client = make_oauth(transport.clone(), browser.clone());
    let cancel = GoogleLoginCancel::new();
    cancel.cancel();
    assert_eq!(oauth_client.login(&cancel), Err(GoogleLoginError::Cancelled));
    assert!(browser.urls().is_empty(), "cancel before launch must not open a browser");
    assert!(transport.requests().is_empty());

    let transport = FakeTransport::new(Vec::new());
    let browser = FakeBrowser::silent();
    let oauth_client = make_oauth(transport.clone(), browser.clone()).with_login_timeout(Duration::from_millis(70));
    let started = Instant::now();
    assert_eq!(
        oauth_client.login(&GoogleLoginCancel::new()),
        Err(GoogleLoginError::TimedOut)
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(transport.requests().is_empty());
    assert_eq!(browser.urls().len(), 1);

    let transport = FakeTransport::new(Vec::new());
    let browser = FakeBrowser::silent();
    let oauth_client = make_oauth(transport.clone(), browser.clone());
    let cancel = GoogleLoginCancel::new();
    let other = cancel.clone();
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(40));
        other.cancel();
    });
    let started = Instant::now();
    assert_eq!(oauth_client.login(&cancel), Err(GoogleLoginError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(1));
    canceller.join().unwrap();
    assert!(transport.requests().is_empty());
}

#[test]
fn transport_timeout_and_userinfo_status_are_distinct_safe_failures() {
    let transport = FakeTransport::new(vec![Err(GoogleHttpError::Timeout)]);
    let browser = FakeBrowser::new(BrowserReply::Code("auth-code-timeout".into()));
    let oauth_client = make_oauth(transport, browser.clone());
    assert_eq!(
        oauth_client.login(&GoogleLoginCancel::new()),
        Err(GoogleLoginError::Transport(GoogleHttpError::Timeout))
    );
    browser.join();

    let transport = FakeTransport::new(vec![
        Ok(token_ok("access-userinfo", Some("refresh"))),
        Ok(GoogleHttpResponse::new(503, "SENSITIVE_UPSTREAM_BODY")),
    ]);
    let browser = FakeBrowser::new(BrowserReply::Code("auth-code-userinfo".into()));
    let oauth_client = make_oauth(transport, browser.clone());
    let error = oauth_client.login(&GoogleLoginCancel::new()).unwrap_err();
    browser.join();
    assert_eq!(error, GoogleLoginError::UserInfoEndpointStatus(503));
    assert!(!format!("{error:?} {error}").contains("SENSITIVE_UPSTREAM_BODY"));
}

fn latest_representable_system_time() -> SystemTime {
    let mut low = 0u64;
    let mut high = u64::MAX;
    while low < high {
        let mid = low + (high - low) / 2 + (high - low) % 2;
        if SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(mid))
            .is_some()
        {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(low))
        .expect("the binary search keeps the largest representable second")
}

#[test]
fn from_stored_validates_tokens_scopes_lifetime_and_expiry_overflow() {
    let scopes: Vec<String> = GOOGLE_SCOPES.iter().map(|scope| scope.to_string()).collect();
    let issued = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let valid = GoogleTokenSet::from_stored(
        "stored-access".to_string(),
        Some("stored-refresh".to_string()),
        3600,
        scopes.clone(),
        issued,
    )
    .unwrap();
    assert_eq!(valid.access_token(), "stored-access");
    assert_eq!(valid.refresh_token(), Some("stored-refresh"));
    assert_eq!(valid.expires_at(), issued + Duration::from_secs(3600));
    assert_eq!(valid.checked_expires_at(), Some(issued + Duration::from_secs(3600)));

    assert_eq!(
        GoogleTokenSet::from_stored(String::new(), Some("r".into()), 3600, scopes.clone(), issued)
            .unwrap_err(),
        GoogleStoredTokenError::InvalidAccessToken
    );
    assert_eq!(
        GoogleTokenSet::from_stored("access\r\ninject".into(), None, 3600, scopes.clone(), issued)
            .unwrap_err(),
        GoogleStoredTokenError::InvalidAccessToken
    );
    assert_eq!(
        GoogleTokenSet::from_stored(
            "access".into(),
            Some("refresh\nmarker".into()),
            3600,
            scopes.clone(),
            issued,
        )
        .unwrap_err(),
        GoogleStoredTokenError::InvalidRefreshToken
    );
    for lifetime in [0, 366 * 24 * 60 * 60 + 1] {
        assert_eq!(
            GoogleTokenSet::from_stored(
                "access".into(),
                Some("refresh".into()),
                lifetime,
                scopes.clone(),
                issued,
            )
            .unwrap_err(),
            GoogleStoredTokenError::InvalidLifetime
        );
    }
    let wrong_scopes = vec![GOOGLE_SCOPE_OPENID.to_string()];
    assert_eq!(
        GoogleTokenSet::from_stored(
            "access".into(),
            Some("refresh".into()),
            3600,
            wrong_scopes,
            issued,
        )
        .unwrap_err(),
        GoogleStoredTokenError::InvalidScopes
    );

    let latest = latest_representable_system_time();
    assert!(latest.checked_add(Duration::from_secs(1)).is_none());
    assert_eq!(
        GoogleTokenSet::from_stored(
            "access".into(),
            Some("refresh".into()),
            1,
            scopes,
            latest,
        )
        .unwrap_err(),
        GoogleStoredTokenError::ExpiresAtOverflow
    );
}

#[test]
fn token_debug_redacts_scope_values_and_token_markers() {
    let scopes: Vec<String> = GOOGLE_SCOPES.iter().map(|scope| scope.to_string()).collect();
    let tokens = GoogleTokenSet::from_stored(
        "ACCESS_MARKER".to_string(),
        Some("REFRESH_MARKER".to_string()),
        60,
        scopes,
        SystemTime::UNIX_EPOCH,
    )
    .unwrap();
    let printed = format!("{tokens:?}");
    for marker in [
        "ACCESS_MARKER",
        "REFRESH_MARKER",
        GOOGLE_SCOPE_OPENID,
        GOOGLE_SCOPE_CALENDAR_EVENTS_READONLY,
    ] {
        assert!(!printed.contains(marker), "{marker} leaked: {printed}");
    }
    assert!(printed.contains("granted_scope_count: 3"));
}

#[test]
fn background_refresh_classification_separates_temporary_refusal_from_a_lost_result() {
    use super::GoogleRefreshFailure::*;
    for error in [
        GoogleLoginError::InvalidGrant,
        GoogleLoginError::ClientRejected,
        GoogleLoginError::ScopeMismatch,
        GoogleLoginError::MissingRefreshToken,
        GoogleLoginError::PreviousTokenRejected,
        GoogleLoginError::TokenEndpointStatus(400),
        GoogleLoginError::TokenEndpointStatus(401),
    ] {
        assert_eq!(error.refresh_failure(), ReauthRequired, "{error:?}");
    }
    for status in [429, 500, 502, 503, 504, 599] {
        assert_eq!(
            GoogleLoginError::TokenEndpointStatus(status).refresh_failure(),
            Temporary,
            "{status}"
        );
    }
    for error in [
        GoogleLoginError::Transport(GoogleHttpError::Timeout),
        GoogleLoginError::Transport(GoogleHttpError::Network),
        GoogleLoginError::Transport(GoogleHttpError::Protocol),
        GoogleLoginError::InvalidTokenResponse,
        GoogleLoginError::TimedOut,
    ] {
        assert_eq!(error.refresh_failure(), ResultLost, "{error:?}");
    }
    // Only a definitive token-endpoint refusal proves that nothing rotated.
    assert_ne!(
        GoogleLoginError::TokenEndpointStatus(503).refresh_failure(),
        GoogleLoginError::Transport(GoogleHttpError::Timeout).refresh_failure()
    );
}


#[test]
fn refresh_temporary_status_keeps_the_retry_after_hint_for_backoff() {
    let previous = bound_tokens(CLIENT_ID, "google-sub-1", Some("old-refresh"));
    let transport = FakeTransport::new(vec![Ok(
        GoogleHttpResponse::new(503, "{\"error\":\"unavailable\"}").with_retry_after("120"),
    )]);
    let browser = FakeBrowser::new(BrowserReply::Code("unused".into()));
    let oauth_client = make_oauth(transport, browser);
    let error = oauth_client.refresh(&previous).unwrap_err();
    assert_eq!(
        error,
        GoogleLoginError::TokenEndpointRetry {
            status: 503,
            retry_after: Some(GoogleRetryAfter::Seconds(120)),
        }
    );
    assert_eq!(error.refresh_failure(), GoogleRefreshFailure::Temporary);
    assert_eq!(error.retry_after(), Some(GoogleRetryAfter::Seconds(120)));
    let printed = format!("{error:?} {error}");
    assert!(!printed.contains("old-refresh"));
    assert!(!printed.contains("ACCESS"));
}

#[test]
fn google_adapter_checks_the_client_binding_before_any_calendar_request() {
    use crate::calendar_sync::coordinator::GoogleSync;
    let transport = FakeTransport::new(vec![Ok(GoogleHttpResponse::new(200, r#"{"items":[]}"#))]);
    let adapter = GoogleAdapter::from_parts(client_config(), transport.clone(), FakeBrowser::silent());
    let wrong = GoogleBoundTokens::new(
        GoogleTokenBinding::new(
            GoogleClientId::new("client-OTHER.apps.googleusercontent.com").unwrap(),
            GoogleSub::new("sub-A").unwrap(),
        ),
        GoogleTokenSet::from_stored(
            "ACCESS".to_owned(),
            Some("REFRESH".to_owned()),
            3600,
            GOOGLE_SCOPES.iter().map(|scope| (*scope).to_owned()).collect(),
            SystemTime::UNIX_EPOCH,
        )
        .unwrap(),
    );
    assert_eq!(
        adapter.list_calendars(&wrong),
        Err(GoogleCalendarError::ClientBinding)
    );
    let week = w_clock_calendar::CalendarWeek::from_monday(
        chrono::NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(),
        "Europe/Moscow".parse().unwrap(),
    )
    .unwrap();
    assert_eq!(
        adapter.list_events(&wrong, &GoogleCalendarId::new("cal-main").unwrap(), week),
        Err(GoogleCalendarError::ClientBinding)
    );
    assert!(
        transport.requests().is_empty(),
        "no request may be sent for a mismatched OAuth client"
    );

    // The right client passes the check and reaches the reader/transport.
    let right = GoogleBoundTokens::new(
        GoogleTokenBinding::new(
            GoogleClientId::new(CLIENT_ID).unwrap(),
            GoogleSub::new("sub-A").unwrap(),
        ),
        GoogleTokenSet::from_stored(
            "ACCESS".to_owned(),
            Some("REFRESH".to_owned()),
            3600,
            GOOGLE_SCOPES.iter().map(|scope| (*scope).to_owned()).collect(),
            SystemTime::UNIX_EPOCH,
        )
        .unwrap(),
    );
    assert_eq!(adapter.list_calendars(&right), Ok(Vec::new()));
    assert_eq!(transport.requests().len(), 1);
}




#[test]
fn google_adapter_reports_unavailable_settings_without_network_not_a_binding_mismatch() {
    use crate::calendar_sync::coordinator::GoogleSync;
    let adapter = GoogleAdapter::unconfigured();
    let tokens = bound_tokens(CLIENT_ID, "google-sub-1", Some("old-refresh"));
    assert_eq!(
        adapter.list_calendars(&tokens),
        Err(GoogleCalendarError::ConfigurationUnavailable)
    );
    let week = w_clock_calendar::CalendarWeek::from_monday(
        chrono::NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(),
        "Europe/Moscow".parse().unwrap(),
    )
    .unwrap();
    assert_eq!(
        adapter.list_events(&tokens, &GoogleCalendarId::new("cal-main").unwrap(), week),
        Err(GoogleCalendarError::ConfigurationUnavailable)
    );
    assert_ne!(
        adapter.list_calendars(&tokens),
        Err(GoogleCalendarError::ClientBinding),
        "unavailable settings are not a proven client id mismatch"
    );
}
