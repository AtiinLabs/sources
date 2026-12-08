//! Sign-in: the credentials every request carries, and how the plugin obtains them.
//!
//! Credentials are always sent explicitly, in every mode, because native image fetches have no
//! cookie jar and the host's jar is not the plugin's to rely on.
//!
//! - `none`: nothing.
//! - `basic_auth`: `Authorization: Basic …` on every request.
//! - `ui_login`: `Authorization: Bearer <access token>`. Access and refresh tokens are stored
//!   with their identity in the same secret envelope. The host clock controls access-token
//!   reuse; refresh or a new username/password login obtains the next token.
//! - `simple_login`: `Cookie: JSESSIONID=<value>` from the server's HTML login form, stored
//!   as a secret.
//!
//! Host-clock deadlines allow native images to reuse checked credentials. Identity and all
//! tokens are persisted together in one secret envelope, never in independent binding writes.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ito_rs::net::NetResponse;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::dto::{AuthCheckData, LoginData, LoginTokens, RefreshTokenData};
use crate::error::{Failure, Result, check_status};
use crate::gql::{anonymous, decode_single, graphql_request, header};
use crate::host::{Host, HttpRequest, Method, SessionMemory};
use crate::queries;
use crate::settings::{Access, Config, Credentials};

/// Atomic secret storage: an identity is never written separately from its tokens.
const SESSION_KEY: &str = "token.session.v1";
const REFRESH_KEY: &str = "refresh";
const COOKIE_KEY: &str = "cookie";
/// Check cookies every five minutes, within the server's documented idle lifetime.
const COOKIE_WINDOW_MS: i64 = 5 * 60 * 1000;
/// Refresh before native transfers encounter expiry.
const EXPIRY_MARGIN_MS: i64 = 30 * 1000;

#[derive(Default, Deserialize, Serialize)]
struct StoredSession {
    identity: String,
    refresh: Option<String>,
    access: Option<String>,
    cookie: Option<String>,
    valid_until_ms: i64,
}
const COOKIE_NAME: &str = "JSESSIONID";

pub type Headers = Vec<(String, String)>;

/// Whether tokens obtained by signing in are stored. A settings action runs against settings
/// the user has not saved yet and must not leave anything behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Persist {
    Tokens,
    Nothing,
}

/// The credentials of one configuration.
pub struct Session<'a, H: Host> {
    host: &'a H,
    config: &'a Config,
    persist: Persist,
}

impl<H: Host> fmt::Debug for Session<'_, H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("mode", &self.config.access.mode())
            .finish_non_exhaustive()
    }
}

impl<'a, H: Host> Session<'a, H> {
    pub fn new(host: &'a H, config: &'a Config, persist: Persist) -> Self {
        Self {
            host,
            config,
            persist,
        }
    }

    /// Whether the session can get a new credential after the server refuses one.
    pub fn reauthenticates(&self) -> bool {
        matches!(
            self.config.access,
            Access::UiLogin(_) | Access::SimpleLogin(_)
        )
    }

    /// The headers an authorized request carries. Signs in first when there is no credential.
    ///
    /// # Errors
    /// [`Failure::LoginRejected`] when the server refuses the username and password, or any
    /// failure of the sign-in requests.
    pub fn headers(&self) -> Result<Headers> {
        Ok(match &self.config.access {
            Access::None => Vec::new(),
            Access::BasicAuth(credentials) => vec![basic_header(credentials)],
            Access::UiLogin(_) => vec![bearer_header(&self.access_token()?)],
            Access::SimpleLogin(_) => vec![cookie_header(&self.session_cookie()?)],
        })
    }

    /// Native image credentials are reused within their host-clock validity window.
    ///
    /// # Errors
    /// See [`Session::headers`].
    pub fn image_headers(&self) -> Result<Headers> {
        Ok(match &self.config.access {
            Access::None => Vec::new(),
            Access::BasicAuth(credentials) => vec![basic_header(credentials)],
            Access::UiLogin(_) => vec![bearer_header(&self.access_token()?)],
            Access::SimpleLogin(_) => vec![cookie_header(&self.checked_session_cookie()?)],
        })
    }

    /// Forgets the credential the server just refused, so the next [`Session::headers`] gets
    /// a new one.
    pub fn reject(&self) {
        self.host.with_memory(|memory| {
            memory.auth_valid_until_ms = 0;
            match &self.config.access {
                Access::UiLogin(_) => memory.access_token = None,
                Access::SimpleLogin(_) => {
                    memory.session_cookie = None;
                    memory.cookie_rejected = true;
                }
                Access::None | Access::BasicAuth(_) => {}
            }
        });
        if self.remembers() {
            let mut stored = self.load_stored();
            stored.access = None;
            stored.cookie = None;
            stored.valid_until_ms = 0;
            self.save_stored(&stored);
        }
    }

    /// Takes over a session cookie the server rotated in an authorized response.
    pub fn adopt(&self, response: &NetResponse) {
        if !matches!(self.config.access, Access::SimpleLogin(_)) {
            return;
        }
        if let Some(cookie) = session_cookie_of(response) {
            let current = self
                .host
                .with_memory(|memory| memory.session_cookie.clone());
            if current.as_deref() != Some(cookie.as_str()) {
                self.remember_cookie(cookie);
            }
        }
    }

    /// Discards what the in-memory session holds when it was made for another server or account
    /// (credentials, the filter defaults of the last search form, the sources that ran out), so
    /// none of it is used under a configuration it does not belong to.
    pub fn bind_memory(&self) {
        let identity = self.config.identity();
        self.host.with_memory(|memory| {
            if memory.identity.as_deref() != Some(identity.as_str()) {
                *memory = SessionMemory::default();
                memory.identity = Some(identity);
            }
        });
    }

    /// Whether this session reads and writes what earlier calls left behind. A settings
    /// action does neither: it must check the credentials it was given, not reuse old ones.
    fn remembers(&self) -> bool {
        self.persist == Persist::Tokens
    }

    fn load_stored(&self) -> StoredSession {
        if !self.remembers() {
            return StoredSession::default();
        }
        let stored = self
            .host
            .get_setting(SESSION_KEY)
            .ok()
            .flatten()
            .and_then(|value| serde_json::from_str::<StoredSession>(&value).ok());
        match stored {
            Some(stored) if stored.identity == self.config.identity() => stored,
            Some(_) => {
                self.host.remove_secret(SESSION_KEY);
                StoredSession::default()
            }
            None => StoredSession::default(),
        }
    }

    fn save_stored(&self, stored: &StoredSession) {
        if self.remembers()
            && let Ok(value) = serde_json::to_string(stored)
        {
            self.host.set_secret(SESSION_KEY, &value);
        }
    }

    fn stored(&self, key: &str) -> Option<String> {
        let stored = self.load_stored();
        match key {
            REFRESH_KEY => stored.refresh,
            COOKIE_KEY => stored.cookie,
            _ => None,
        }
        .filter(|token| !token.is_empty())
    }

    fn store(&self, key: &str, token: &str) {
        if !self.remembers() {
            return;
        }
        let mut stored = self.load_stored();
        stored.identity = self.config.identity();
        match key {
            REFRESH_KEY => stored.refresh = Some(token.to_owned()),
            COOKIE_KEY => {
                stored.cookie = Some(token.to_owned());
                stored.valid_until_ms = self.host.now_ms().saturating_add(COOKIE_WINDOW_MS);
            }
            _ => return,
        }
        self.save_stored(&stored);
    }

    fn credentials(&self) -> Result<&'a Credentials> {
        self.config
            .access
            .credentials()
            .ok_or(Failure::MissingCredentials)
    }

    // ---- ui_login -------------------------------------------------------------------------

    fn access_token(&self) -> Result<String> {
        let now = self.host.now_ms();
        if self.remembers() {
            if let Some(token) = self.host.with_memory(|memory| {
                (now < memory.auth_valid_until_ms)
                    .then(|| memory.access_token.clone())
                    .flatten()
            }) {
                return Ok(token);
            }
            let mut stored = self.load_stored();
            if now < stored.valid_until_ms
                && let Some(token) = stored.access.take()
            {
                self.host.with_memory(|memory| {
                    memory.access_token = Some(token.clone());
                    memory.auth_valid_until_ms = stored.valid_until_ms;
                });
                return Ok(token);
            }
        }
        self.mint_access_token()
    }

    /// A new access token: from the stored refresh token, or by signing in.
    fn mint_access_token(&self) -> Result<String> {
        if let Some(refresh) = self.stored(REFRESH_KEY) {
            match self.exchange_refresh_token(&refresh) {
                Ok(access) => return Ok(self.remember_access(access)),
                Err(failure) if failure.is_transient() => return Err(failure),
                // An expired or revoked refresh token: sign in again.
                Err(_) => {}
            }
        }
        let tokens = self.login()?;
        self.store(REFRESH_KEY, &tokens.refresh_token);
        Ok(self.remember_access(tokens.access_token))
    }

    fn remember_access(&self, token: String) -> String {
        if self.remembers() {
            let valid_until_ms = access_deadline(&token).unwrap_or(self.host.now_ms());
            self.host.with_memory(|memory| {
                memory.access_token = Some(token.clone());
                memory.auth_valid_until_ms = valid_until_ms;
            });
            let mut stored = self.load_stored();
            stored.identity = self.config.identity();
            stored.access = Some(token.clone());
            stored.valid_until_ms = valid_until_ms;
            self.save_stored(&stored);
        }
        token
    }

    fn exchange_refresh_token(&self, refresh: &str) -> Result<String> {
        let operation =
            queries::REFRESH_TOKEN.with(json!({ "input": { "refreshToken": refresh } }));
        let data: RefreshTokenData = anonymous(self.host, &self.config.base(), &operation)?;
        Ok(data.refreshed.access_token)
    }

    fn login(&self) -> Result<LoginTokens> {
        let credentials = self.credentials()?;
        self.refuse_known_rejection()?;
        let operation = queries::LOGIN.with(json!({
            "input": { "username": credentials.username, "password": credentials.password }
        }));
        let data: LoginData =
            self.note_rejection(anonymous(self.host, &self.config.base(), &operation))?;
        Ok(data.login)
    }

    // ---- rejected sign-ins ----------------------------------------------------------------

    /// A digest of the credentials, to recognise them without keeping them.
    fn credentials_digest(&self) -> Result<String> {
        let credentials = self.credentials()?;
        Ok(crate::keys::identity_digest(&[
            &self.config.identity(),
            &credentials.password,
        ]))
    }

    /// Fails at once when the server already refused exactly these credentials, so a wrong
    /// saved password does not repeat the whole sign-in for every request. Changing the
    /// password (or the account) makes the credentials different, and the next call tries.
    fn refuse_known_rejection(&self) -> Result<()> {
        if !self.remembers() {
            return Ok(());
        }
        let digest = self.credentials_digest()?;
        let known = self
            .host
            .with_memory(|memory| memory.rejected_credentials.as_deref() == Some(digest.as_str()));
        if known {
            Err(Failure::LoginRejected)
        } else {
            Ok(())
        }
    }

    /// Records the outcome of a sign-in: a rejection is remembered, a success forgets one.
    fn note_rejection<T>(&self, outcome: Result<T>) -> Result<T> {
        if self.remembers() {
            match &outcome {
                Err(Failure::LoginRejected) => {
                    let digest = self.credentials_digest()?;
                    self.host
                        .with_memory(|memory| memory.rejected_credentials = Some(digest));
                }
                Ok(_) => self
                    .host
                    .with_memory(|memory| memory.rejected_credentials = None),
                Err(_) => {}
            }
        }
        outcome
    }

    // ---- simple_login ---------------------------------------------------------------------

    fn session_cookie(&self) -> Result<String> {
        if self.remembers() {
            let (known, rejected) = self
                .host
                .with_memory(|memory| (memory.session_cookie.clone(), memory.cookie_rejected));
            if let Some(cookie) = known {
                return Ok(cookie);
            }
            if !rejected
                && let Some(cookie) = self.stored(COOKIE_KEY).filter(|c| valid_cookie_value(c))
            {
                self.host
                    .with_memory(|memory| memory.session_cookie = Some(cookie.clone()));
                return Ok(cookie);
            }
        }
        self.sign_in_with_form()
    }

    /// Periodically checks cookies, and otherwise reuses the clock-backed secret envelope.
    fn checked_session_cookie(&self) -> Result<String> {
        let cookie = self.session_cookie()?;
        let now = self.host.now_ms();
        if self.remembers() {
            let until = self.host.with_memory(|memory| memory.auth_valid_until_ms);
            let until = until.max(self.load_stored().valid_until_ms);
            if now < until {
                return Ok(cookie);
            }
        }
        let operation = queries::AUTH_CHECK.with(json!({}));
        let request = graphql_request(
            &self.config.base(),
            &operation.body(),
            vec![cookie_header(&cookie)],
        )?;
        let response = self.host.send(&request)?;
        match decode_single::<AuthCheckData>(&response) {
            Ok(_) => {
                self.adopt(&response);
                self.host.with_memory(|memory| {
                    memory.auth_valid_until_ms = now.saturating_add(COOKIE_WINDOW_MS)
                });
                let mut stored = self.load_stored();
                stored.valid_until_ms = now.saturating_add(COOKIE_WINDOW_MS);
                self.save_stored(&stored);
                Ok(self
                    .host
                    .with_memory(|memory| memory.session_cookie.clone())
                    .unwrap_or(cookie))
            }
            Err(Failure::Unauthorized) => {
                self.reject();
                self.sign_in_with_form()
            }
            Err(failure) => Err(failure),
        }
    }

    fn remember_cookie(&self, cookie: String) {
        if !self.remembers() {
            return;
        }
        self.store(COOKIE_KEY, &cookie);
        self.host.with_memory(|memory| {
            memory.session_cookie = Some(cookie);
            memory.cookie_rejected = false;
            memory.auth_valid_until_ms = self.host.now_ms().saturating_add(COOKIE_WINDOW_MS);
        });
    }

    /// Signs in through the server's HTML form: read the login page for its CSRF token (each
    /// read invalidates earlier tokens, so nothing else may run in between), then post the
    /// form. A success is a `303`; the server answers a failure with the login page again.
    fn sign_in_with_form(&self) -> Result<String> {
        self.refuse_known_rejection()?;
        let outcome = self.post_login_form();
        self.note_rejection(outcome)
    }

    fn post_login_form(&self) -> Result<String> {
        let credentials = self.credentials()?;
        let base = self.config.base();

        let page = self.host.send(&HttpRequest {
            method: Method::Get,
            url: format!("{base}/login.html"),
            headers: vec![("Accept".to_owned(), "text/html".to_owned())],
            body: None,
        })?;
        check_status(page.status)?;
        let html = String::from_utf8_lossy(&page.body);
        let csrf = csrf_token(&html).ok_or(Failure::Unreadable)?;

        let mut headers = vec![
            (
                "Content-Type".to_owned(),
                "application/x-www-form-urlencoded".to_owned(),
            ),
            ("Accept".to_owned(), "text/html".to_owned()),
        ];
        let page_cookie = session_cookie_of(&page);
        if let Some(cookie) = &page_cookie {
            headers.push(cookie_header(cookie));
        }
        let form = format!(
            "user={}&pass={}&csrf-token={}",
            form_encode(&credentials.username),
            form_encode(&credentials.password),
            form_encode(csrf),
        );
        let response = self.host.send(&HttpRequest {
            method: Method::Post,
            url: format!("{base}/login.html?redirect=%2F"),
            headers,
            body: Some(form.into_bytes()),
        })?;
        match response.status {
            303 => {}
            200..=299 => return Err(Failure::LoginRejected),
            status => {
                check_status(status)?;
                return Err(Failure::LoginRejected);
            }
        }
        // A 303 means the credentials were right. The session is the cookie it sets, or else
        // the one the form was posted with; with neither there is nothing to authenticate with.
        let cookie = session_cookie_of(&response)
            .or(page_cookie)
            .ok_or(Failure::Unreadable)?;
        self.remember_cookie(cookie.clone());
        Ok(cookie)
    }
}

/// JWT expiry is a cache deadline, not proof of authentication.
fn access_deadline(token: &str) -> Option<i64> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("exp")?
        .as_i64()?
        .checked_mul(1000)?
        .checked_sub(EXPIRY_MARGIN_MS)
}

/// `Authorization: Basic base64(user:password)`.
fn basic_header(credentials: &Credentials) -> (String, String) {
    (
        "Authorization".to_owned(),
        format!(
            "Basic {}",
            STANDARD.encode(format!("{}:{}", credentials.username, credentials.password))
        ),
    )
}

fn bearer_header(token: &str) -> (String, String) {
    ("Authorization".to_owned(), format!("Bearer {token}"))
}

fn cookie_header(value: &str) -> (String, String) {
    ("Cookie".to_owned(), format!("{COOKIE_NAME}={value}"))
}

/// A cookie value the plugin is willing to put in a header.
fn valid_cookie_value(value: &str) -> bool {
    (1..=256).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_~".contains(&byte))
}

/// The last live `JSESSIONID` a response sets.
///
/// A host merges repeated `Set-Cookie` headers into one string, so it is cut into cookies at
/// each `, <name>=` (a comma inside an `Expires` date is followed by a day number, not a name)
/// and at line breaks. A cookie the server expires (`Max-Age=0`, or an `Expires` in 1970, the
/// way servers delete one) is not a session.
fn session_cookie_of(response: &NetResponse) -> Option<String> {
    let set_cookie = header(response, "set-cookie")?;
    let mut found = None;
    for cookie in split_set_cookies(set_cookie) {
        let (pair, attributes) = cookie.split_once(';').unwrap_or((cookie, ""));
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if name.trim() == COOKIE_NAME
            && valid_cookie_value(value)
            && value != "deleted"
            && !deletes_cookie(attributes)
        {
            found = Some(value.to_owned());
        }
    }
    found
}

/// The cookies of a merged `Set-Cookie` header, each with its attributes.
fn split_set_cookies(merged: &str) -> Vec<&str> {
    let mut cookies = Vec::new();
    for line in merged.lines() {
        let mut start = 0;
        for (index, _) in line.match_indices(", ") {
            if starts_with_cookie_name(&line[index + 2..]) {
                cookies.push(line[start..index].trim());
                start = index + 2;
            }
        }
        cookies.push(line[start..].trim());
    }
    cookies
}

/// Whether `text` begins `name=`, with a name made of cookie-name characters.
fn starts_with_cookie_name(text: &str) -> bool {
    let name = text.split('=').next().unwrap_or_default();
    text.contains('=')
        && !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

/// Whether the attributes of a `Set-Cookie` delete the cookie.
fn deletes_cookie(attributes: &str) -> bool {
    attributes.split(';').any(|attribute| {
        let Some((name, value)) = attribute.split_once('=') else {
            return false;
        };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "max-age" => value.parse::<i64>().is_ok_and(|seconds| seconds <= 0),
            // `Thu, 01 Jan 1970 00:00:00 GMT`: the year is the last-but-one field of three.
            "expires" => value
                .split_whitespace()
                .find_map(|part| part.parse::<u32>().ok().filter(|year| *year > 31))
                .is_some_and(|year| year <= 1970),
            _ => false,
        }
    })
}

/// The value of the hidden `csrf-token` input of the login page, whichever order its
/// attributes come in.
fn csrf_token(html: &str) -> Option<&str> {
    let name = html.find("name=\"csrf-token\"")?;
    let tag_start = html[..name].rfind('<')?;
    let tag_end = name + html[name..].find('>')?;
    let tag = &html[tag_start..tag_end];
    let value_start = tag.find("value=\"")? + "value=\"".len();
    let value = &tag[value_start..];
    let value = &value[..value.find('"')?];
    (!value.is_empty()).then_some(value)
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// `application/x-www-form-urlencoded` encoding of one value.
fn form_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::SourcesData;
    use crate::gql::Client;
    use crate::testing::{
        FakeHost, GRAPHQL, PASSWORD, USERNAME, assert_not_in_urls, body_json, fixtures,
        fixtures::auth, header as request_header, message,
    };

    const BASE: &str = crate::testing::BASE;
    const COOKIE: &str = "node01a2b3c4d5e6f7g8h9i0j1k2l3m.node0";

    fn login_url() -> String {
        format!("{BASE}/login.html")
    }

    fn form_url() -> String {
        format!("{BASE}/login.html?redirect=%2F")
    }

    fn sources(client: &Client<'_, FakeHost>) -> Result<SourcesData> {
        client.run(&queries::SOURCES_ALL.with(json!({})))
    }

    // ---- helpers --------------------------------------------------------------------------

    #[test]
    fn csrf_tokens_are_found_in_either_attribute_order() {
        let page = Exchange::page();
        assert_eq!(
            csrf_token(&page),
            Some("00000000-aaaa-4bbb-8ccc-000000000000")
        );
        assert_eq!(
            csrf_token(r#"<input value="abc" type="hidden" name="csrf-token"/>"#),
            Some("abc")
        );
        assert_eq!(csrf_token(r#"<input name="csrf-token" value=""/>"#), None);
        assert_eq!(csrf_token("<p>nothing</p>"), None);
    }

    struct Exchange;
    impl Exchange {
        fn page() -> String {
            crate::testing::Exchange::parse(auth::SIMPLE_LOGIN_PAGE).body
        }
    }

    #[test]
    fn form_values_are_percent_encoded() {
        assert_eq!(form_encode("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
        assert_eq!(form_encode("plain-._~09AZaz"), "plain-._~09AZaz");
    }

    #[test]
    fn the_session_cookie_is_read_from_a_merged_set_cookie_header() {
        let response = |value: &str| NetResponse {
            status: 200,
            headers: [("Set-Cookie".to_owned(), value.to_owned())].into(),
            body: Vec::new(),
        };
        let merged = response(
            "other=1; Path=/, JSESSIONID=old.node0; Path=/; HttpOnly, JSESSIONID=new.node0; Path=/; HttpOnly",
        );
        assert_eq!(session_cookie_of(&merged).as_deref(), Some("new.node0"));
        let expired = response("JSESSIONID=gone.node0; Max-Age=0; Path=/");
        assert_eq!(session_cookie_of(&expired), None);
        let unrelated = response("suwayomi-basic-csrf=abc; Path=/");
        assert_eq!(session_cookie_of(&unrelated), None);
        let odd = response("JSESSIONID=a b; Path=/");
        assert_eq!(
            session_cookie_of(&odd),
            None,
            "a space cannot be in a cookie value"
        );
        let deleted_later =
            response("JSESSIONID=new.node0; Path=/; HttpOnly, old=1; Max-Age=0; Path=/");
        assert_eq!(
            session_cookie_of(&deleted_later).as_deref(),
            Some("new.node0"),
            "the next cookie's Max-Age is not this cookie's"
        );
        let expired_by_date =
            response("JSESSIONID=gone.node0; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Path=/");
        assert_eq!(session_cookie_of(&expired_by_date), None);
        let future = response(
            "JSESSIONID=live.node0; Expires=Wed, 21 Oct 2037 07:28:00 GMT; Path=/, other=1",
        );
        assert_eq!(session_cookie_of(&future).as_deref(), Some("live.node0"));
        let lines = response("a=1; Path=/\nJSESSIONID=line.node0; Path=/");
        assert_eq!(session_cookie_of(&lines).as_deref(), Some("line.node0"));
        assert_eq!(
            session_cookie_of(&NetResponse {
                status: 200,
                headers: Default::default(),
                body: Vec::new()
            }),
            None
        );
    }

    // ---- none and basic_auth --------------------------------------------------------------

    #[test]
    fn no_sign_in_sends_no_credentials() {
        let host = FakeHost::configured().graphql(&["query SourcesAll"], fixtures::SOURCES);
        sources(&Client::connect(&host).unwrap()).unwrap();
        let request = &host.requests()[0];
        assert_eq!(request_header(request, "Authorization"), None);
        assert_eq!(request_header(request, "Cookie"), None);
    }

    #[test]
    fn basic_auth_sends_the_encoded_credentials_on_every_request() {
        let host =
            FakeHost::signed_in("basic_auth").graphql(&["query SourcesAll"], fixtures::SOURCES);
        let client = Client::connect(&host).unwrap();
        sources(&client).unwrap();
        sources(&client).unwrap();
        let expected = format!(
            "Basic {}",
            STANDARD.encode(format!("{USERNAME}:{PASSWORD}"))
        );
        for request in host.requests() {
            assert_eq!(
                request_header(&request, "Authorization"),
                Some(expected.as_str())
            );
        }
        assert_eq!(
            host.requests().len(),
            2,
            "basic_auth never signs in or retries"
        );
        assert!(host.secret_writes().is_empty());
    }

    #[test]
    fn basic_auth_rejection_is_a_404_with_a_challenge_and_means_denied() {
        let host = FakeHost::signed_in("basic_auth").exchange(
            Method::Post,
            GRAPHQL,
            &["query SourcesAll"],
            auth::BASIC_UNAUTHORIZED,
        );
        let failure = sources(&Client::connect(&host).unwrap()).unwrap_err();
        assert_eq!(message(failure), crate::error::DENIED);
        assert_eq!(host.requests().len(), 1);
    }

    #[test]
    fn a_bare_404_is_a_missing_endpoint_not_a_rejected_login() {
        let host = FakeHost::signed_in("basic_auth").respond(
            Method::Post,
            GRAPHQL,
            &["query SourcesAll"],
            404,
            "Not Found",
        );
        let failure = sources(&Client::connect(&host).unwrap()).unwrap_err();
        assert_eq!(message(failure), crate::error::HTTP_NOT_FOUND);
    }

    // ---- ui_login -------------------------------------------------------------------------

    fn ui_host() -> FakeHost {
        FakeHost::signed_in("ui_login")
    }

    fn bearer(request: &HttpRequest) -> String {
        request_header(request, "Authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .expect("a bearer token")
            .to_owned()
    }

    #[test]
    fn ui_login_signs_in_once_and_stores_an_atomic_secret_envelope() {
        let host = ui_host()
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .graphql(&["query SourcesAll"], fixtures::SOURCES);
        let client = Client::connect(&host).unwrap();
        sources(&client).unwrap();
        sources(&client).unwrap();

        assert_eq!(
            host.operations(),
            ["mutation Login", "query SourcesAll", "query SourcesAll"]
        );
        let login = body_json(&host.requests()[0]);
        assert_eq!(login["variables"]["input"]["username"], USERNAME);
        assert_eq!(request_header(&host.requests()[0], "Authorization"), None);

        let access = bearer(&host.requests()[1]);
        assert_eq!(
            bearer(&host.requests()[2]),
            access,
            "the access token is reused"
        );
        assert!(
            host.secret_writes()
                .iter()
                .all(|key| key == "token.session.v1")
        );
        let stored = host.stored_token("refresh").unwrap();
        assert_ne!(stored, access);
        assert_eq!(
            host.stored_token("access").as_deref(),
            Some(access.as_str())
        );
        assert!(host.stored_token("cookie").is_none());
    }

    #[test]
    fn ui_login_prefers_the_stored_refresh_token_over_the_password() {
        let host = ui_host()
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .exchange(
                Method::Post,
                GRAPHQL,
                &["mutation RefreshToken"],
                auth::UI_REFRESH,
            )
            .graphql(&["query SourcesAll"], fixtures::SOURCES);
        sources(&Client::connect(&host).unwrap()).unwrap();
        // A new wasm instance remembers nothing but the stored token.
        host.with_memory(|memory| memory.access_token = None);
        host.set_now_ms(1_796_470_100_000);
        sources(&Client::connect(&host).unwrap()).unwrap();
        assert_eq!(
            host.operations(),
            [
                "mutation Login",
                "query SourcesAll",
                "mutation RefreshToken",
                "query SourcesAll"
            ]
        );
        let refresh = body_json(&host.requests()[2]);
        assert_eq!(
            refresh["variables"]["input"]["refreshToken"].as_str(),
            host.stored_token("refresh").as_deref()
        );
    }

    #[test]
    fn ui_login_falls_back_to_the_password_when_the_refresh_token_is_rejected() {
        let host = ui_host()
            .token("refresh", "expired-refresh-token")
            .token_binding(&Config::load(&ui_host()).unwrap().identity())
            .exchange(
                Method::Post,
                GRAPHQL,
                &["mutation RefreshToken"],
                auth::UI_REFRESH_REJECTED,
            )
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .graphql(&["query SourcesAll"], fixtures::SOURCES);
        sources(&Client::connect(&host).unwrap()).unwrap();
        assert_eq!(
            host.operations(),
            [
                "mutation RefreshToken",
                "mutation Login",
                "query SourcesAll"
            ]
        );
        assert_ne!(
            host.stored_token("refresh").as_deref(),
            Some("expired-refresh-token")
        );
    }

    #[test]
    fn an_expired_access_token_is_replaced_once_and_the_request_repeated() {
        let host = ui_host()
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .exchange(
                Method::Post,
                GRAPHQL,
                &["mutation RefreshToken"],
                auth::UI_REFRESH,
            )
            .exchange(
                Method::Post,
                GRAPHQL,
                &["query SourcesAll"],
                auth::UI_EXPIRED,
            )
            .graphql(&["query SourcesAll"], fixtures::SOURCES);
        let sources = sources(&Client::connect(&host).unwrap()).unwrap();
        assert_eq!(sources.sources.nodes.len(), 3);
        assert_eq!(
            host.operations(),
            [
                "mutation Login",
                "query SourcesAll",
                "mutation RefreshToken",
                "query SourcesAll"
            ]
        );
    }

    #[test]
    fn a_second_unauthorized_answer_is_denied_not_retried_again() {
        let host = ui_host()
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .exchange(
                Method::Post,
                GRAPHQL,
                &["mutation RefreshToken"],
                auth::UI_REFRESH,
            )
            .exchange(
                Method::Post,
                GRAPHQL,
                &["query SourcesAll"],
                auth::UI_EXPIRED,
            );
        let failure = sources(&Client::connect(&host).unwrap()).unwrap_err();
        assert_eq!(message(failure), crate::error::DENIED);
        assert_eq!(
            host.operations()
                .iter()
                .filter(|op| *op == "query SourcesAll")
                .count(),
            2
        );
    }

    #[test]
    fn wrong_ui_login_credentials_are_rejected() {
        let host = ui_host().exchange(
            Method::Post,
            GRAPHQL,
            &["mutation Login"],
            auth::UI_LOGIN_REJECTED,
        );
        let failure = sources(&Client::connect(&host).unwrap()).unwrap_err();
        assert_eq!(message(failure), crate::error::LOGIN_REJECTED);
        assert!(host.secret_writes().is_empty());
    }

    #[test]
    fn tokens_minted_for_another_account_are_discarded() {
        let other = FakeHost::signed_in("ui_login").setting("username", "someone-else");
        let stale_identity = Config::load(&other).unwrap().identity();
        let host = ui_host()
            .token("refresh", "tokens-of-someone-else")
            .token_binding(&stale_identity)
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .graphql(&["query SourcesAll"], fixtures::SOURCES);
        sources(&Client::connect(&host).unwrap()).unwrap();
        assert_eq!(host.operations(), ["mutation Login", "query SourcesAll"]);
        assert_eq!(
            host.stored_token("identity").unwrap(),
            Config::load(&host).unwrap().identity()
        );
    }

    #[test]
    fn tokens_for_another_identity_are_deleted_not_just_ignored() {
        let other = FakeHost::signed_in("ui_login").setting("username", "someone-else");
        let stale_identity = Config::load(&other).unwrap().identity();
        let host = ui_host()
            .token("refresh", "tokens-of-someone-else")
            .token("cookie", "cookie-of-someone-else")
            .token_binding(&stale_identity)
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .graphql(&["query SourcesAll"], fixtures::SOURCES);
        sources(&Client::connect(&host).unwrap()).unwrap();
        let removed = host.secret_removals();
        assert!(removed.iter().any(|key| key == "token.session.v1"));
        assert_ne!(
            host.stored_token("refresh").as_deref(),
            Some("tokens-of-someone-else")
        );
        assert!(host.stored_token("cookie").is_none());
    }

    #[test]
    fn tokens_for_this_identity_are_never_deleted() {
        let host = ui_host()
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .exchange(
                Method::Post,
                GRAPHQL,
                &["mutation RefreshToken"],
                auth::UI_REFRESH,
            )
            .graphql(&["query SourcesAll"], fixtures::SOURCES);
        sources(&Client::connect(&host).unwrap()).unwrap();
        host.with_memory(|memory| memory.access_token = None);
        sources(&Client::connect(&host).unwrap()).unwrap();
        assert!(host.secret_removals().is_empty());
    }

    #[test]
    fn a_test_never_reuses_a_stored_token_so_the_entered_password_is_checked() {
        // Tokens exist for this very account, but the draft password is wrong.
        let identity = Config::load(&ui_host()).unwrap().identity();
        let host = ui_host()
            .token("refresh", "stored-refresh-token")
            .token_binding(&identity)
            .exchange(
                Method::Post,
                GRAPHQL,
                &["mutation Login"],
                auth::UI_LOGIN_REJECTED,
            );
        let failure = sources(&Client::connect_ephemeral(&host).unwrap()).unwrap_err();
        assert_eq!(message(failure), crate::error::LOGIN_REJECTED);
        assert_eq!(
            host.operations(),
            ["mutation Login"],
            "no refresh with the stored token"
        );

        let identity = Config::load(&simple_host()).unwrap().identity();
        let host = simple_host()
            .token("cookie", "stored.node0")
            .token_binding(&identity)
            .exchange(Method::Get, &login_url(), &[], auth::SIMPLE_LOGIN_PAGE)
            .exchange(Method::Post, &form_url(), &[], auth::SIMPLE_LOGIN_REJECTED);
        let failure = sources(&Client::connect_ephemeral(&host).unwrap()).unwrap_err();
        assert_eq!(message(failure), crate::error::LOGIN_REJECTED);
        assert!(host.secret_removals().is_empty(), "a test deletes nothing");
    }

    #[test]
    fn a_test_ignores_the_session_memory_of_the_saved_settings() {
        let host = ui_host().exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN);
        Client::connect(&host).unwrap();
        host.with_memory(|memory| memory.access_token = Some("saved-password-token".into()));
        let host = host.graphql(&["query SourcesAll"], fixtures::SOURCES);
        sources(&Client::connect_ephemeral(&host).unwrap()).unwrap();
        assert_eq!(host.operations(), ["mutation Login", "query SourcesAll"]);
        assert_eq!(
            host.memory().access_token.as_deref(),
            Some("saved-password-token"),
            "and leaves it alone"
        );
    }

    #[test]
    fn a_rejected_saved_password_is_not_tried_again_until_it_changes() {
        for mode in ["ui_login", "simple_login"] {
            // The server refuses the first sign-in and accepts the second.
            let host = if mode == "ui_login" {
                ui_host()
                    .exchange(
                        Method::Post,
                        GRAPHQL,
                        &["mutation Login"],
                        auth::UI_LOGIN_REJECTED,
                    )
                    .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            } else {
                simple_host()
                    .exchange(Method::Get, &login_url(), &[], auth::SIMPLE_LOGIN_PAGE)
                    .exchange(Method::Post, &form_url(), &[], auth::SIMPLE_LOGIN_REJECTED)
                    .exchange(Method::Post, &form_url(), &[], auth::SIMPLE_LOGIN_ACCEPTED)
            }
            .graphql(&["query SourcesAll"], fixtures::SOURCES);

            let first = sources(&Client::connect(&host).unwrap()).unwrap_err();
            assert_eq!(message(first), crate::error::LOGIN_REJECTED, "{mode}");
            let sent = host.requests().len();
            for _ in 0..3 {
                let again = sources(&Client::connect(&host).unwrap()).unwrap_err();
                assert_eq!(message(again), crate::error::LOGIN_REJECTED, "{mode}");
            }
            assert_eq!(
                host.requests().len(),
                sent,
                "{mode}: no further sign-in requests"
            );

            // The user corrects the password: the next call signs in.
            host.set_setting("password", "corrected-password");
            sources(&Client::connect(&host).unwrap()).unwrap();
            assert!(host.memory().rejected_credentials.is_none(), "{mode}");
        }
    }

    #[test]
    fn changing_only_the_password_keeps_the_same_account_tokens() {
        let host = ui_host()
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .exchange(
                Method::Post,
                GRAPHQL,
                &["mutation RefreshToken"],
                auth::UI_REFRESH,
            )
            .graphql(&["query SourcesAll"], fixtures::SOURCES);
        sources(&Client::connect(&host).unwrap()).unwrap();
        host.set_setting("password", "changed-password");
        host.with_memory(|memory| memory.access_token = None);
        host.set_now_ms(1_796_470_100_000);
        sources(&Client::connect(&host).unwrap()).unwrap();
        assert_eq!(host.operations()[2], "mutation RefreshToken");
    }

    #[test]
    fn a_client_for_another_server_forgets_what_the_session_held() {
        let host = ui_host()
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .graphql(&["query SourcesAll"], fixtures::SOURCES);
        sources(&Client::connect(&host).unwrap()).unwrap();
        host.with_memory(|memory| {
            memory
                .filter_defaults
                .insert("f.1.0.v.0000".into(), "x".into());
            memory.ended.insert(("1".into(), "q".into()), 1);
        });
        // The same configuration keeps it.
        Client::connect(&host).unwrap();
        assert!(host.memory().access_token.is_some());
        assert_eq!(host.memory().filter_defaults.len(), 1);

        host.set_setting("server_url", "http://other.test:4567");
        Client::connect(&host).unwrap();
        let memory = host.memory();
        assert!(memory.access_token.is_none());
        assert!(memory.filter_defaults.is_empty() && memory.ended.is_empty());
    }

    #[test]
    fn an_ephemeral_session_stores_nothing() {
        let host = ui_host()
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .graphql(&["query SourcesAll"], fixtures::SOURCES);
        sources(&Client::connect_ephemeral(&host).unwrap()).unwrap();
        assert!(host.secret_writes().is_empty());
        assert!(host.stored_token("refresh").is_none());
    }

    #[test]
    fn native_images_reuse_access_until_the_host_clock_deadline() {
        let host = ui_host()
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .exchange(
                Method::Post,
                GRAPHQL,
                &["mutation RefreshToken"],
                auth::UI_REFRESH,
            );
        let client = Client::connect(&host).unwrap();
        let headers = client.session().image_headers().unwrap();
        assert_eq!(
            host.operations(),
            ["mutation Login"],
            "no refresh token yet, so it signs in"
        );
        assert!(headers[0].1.starts_with("Bearer "));
        let again = client.session().image_headers().unwrap();
        assert_eq!(host.operations(), ["mutation Login"]);
        host.with_memory(|memory| *memory = SessionMemory::default());
        let sandbox = Client::connect(&host).unwrap();
        assert_eq!(sandbox.session().image_headers().unwrap(), again);
        assert_eq!(
            host.operations(),
            ["mutation Login"],
            "another sandbox reuses the envelope"
        );
        host.set_now_ms(1_796_470_100_000);
        sandbox.session().image_headers().unwrap();
        assert_eq!(
            host.operations(),
            ["mutation Login", "mutation RefreshToken"]
        );
        assert!(again[0].1.starts_with("Bearer "));
    }

    // ---- simple_login ---------------------------------------------------------------------

    fn simple_host() -> FakeHost {
        FakeHost::signed_in("simple_login")
    }

    fn with_login_flow(host: FakeHost) -> FakeHost {
        host.exchange(Method::Get, &login_url(), &[], auth::SIMPLE_LOGIN_PAGE)
            .exchange(Method::Post, &form_url(), &[], auth::SIMPLE_LOGIN_ACCEPTED)
    }

    fn cookie_of(request: &HttpRequest) -> Option<&str> {
        request_header(request, "Cookie")
    }

    /// The `Cookie` header of each GraphQL request sent, in order.
    fn graphql_cookies(host: &FakeHost) -> Vec<Option<String>> {
        host.requests()
            .iter()
            .filter(|request| request.url == GRAPHQL)
            .map(|request| cookie_of(request).map(str::to_owned))
            .collect()
    }

    #[test]
    fn simple_login_reads_the_form_then_posts_it_with_the_same_session() {
        let host = with_login_flow(simple_host()).graphql(&["query SourcesAll"], fixtures::SOURCES);
        let client = Client::connect(&host).unwrap();
        sources(&client).unwrap();

        let requests = host.requests();
        assert_eq!(requests[0].method, Method::Get);
        assert_eq!(requests[0].url, login_url());
        assert_eq!(
            cookie_of(&requests[0]),
            None,
            "no stale cookie on the page read"
        );

        let post = &requests[1];
        assert_eq!(post.method, Method::Post);
        assert_eq!(post.url, form_url());
        assert_eq!(
            request_header(post, "Content-Type"),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(
            cookie_of(post),
            Some(format!("JSESSIONID={COOKIE}").as_str())
        );
        let body = String::from_utf8(post.body.clone().unwrap()).unwrap();
        assert_eq!(
            body,
            format!(
                "user={USERNAME}&pass={PASSWORD}&csrf-token=00000000-aaaa-4bbb-8ccc-000000000000"
            )
        );
        assert_eq!(
            cookie_of(&requests[2]),
            Some(format!("JSESSIONID={COOKIE}").as_str())
        );
        assert_eq!(host.stored_token("cookie").as_deref(), Some(COOKIE));
    }

    #[test]
    fn simple_login_sends_the_cookie_explicitly_on_every_request() {
        let host = with_login_flow(simple_host()).graphql(&["query SourcesAll"], fixtures::SOURCES);
        let client = Client::connect(&host).unwrap();
        sources(&client).unwrap();
        sources(&client).unwrap();
        for request in host.requests().iter().filter(|r| r.url == GRAPHQL) {
            assert_eq!(
                cookie_of(request),
                Some(format!("JSESSIONID={COOKIE}").as_str())
            );
        }
        assert_eq!(
            host.requests()
                .iter()
                .filter(|r| r.url == login_url())
                .count(),
            1
        );
    }

    #[test]
    fn a_login_page_the_server_answers_again_is_a_rejection() {
        let host = simple_host()
            .exchange(Method::Get, &login_url(), &[], auth::SIMPLE_LOGIN_PAGE)
            .exchange(Method::Post, &form_url(), &[], auth::SIMPLE_LOGIN_REJECTED);
        let failure = sources(&Client::connect(&host).unwrap()).unwrap_err();
        assert_eq!(message(failure), crate::error::LOGIN_REJECTED);
        assert!(host.secret_writes().is_empty());
    }

    /// The accepted-login exchange with its `Set-Cookie` removed.
    fn accepted_without_cookie() -> String {
        let accepted = crate::testing::Exchange::parse(auth::SIMPLE_LOGIN_ACCEPTED);
        serde_json::json!({
            "status": accepted.status,
            "headers": { "Location": "/" },
            "body": accepted.body,
        })
        .to_string()
    }

    /// The login page exchange with its `Set-Cookie` removed.
    fn page_without_cookie() -> String {
        let page = crate::testing::Exchange::parse(auth::SIMPLE_LOGIN_PAGE);
        serde_json::json!({
            "status": page.status,
            "headers": { "Content-Type": "text/html" },
            "body": page.body,
        })
        .to_string()
    }

    #[test]
    fn a_303_that_sets_no_cookie_keeps_the_session_the_form_was_posted_with() {
        let host = simple_host()
            .exchange(Method::Get, &login_url(), &[], auth::SIMPLE_LOGIN_PAGE)
            .exchange(Method::Post, &form_url(), &[], &accepted_without_cookie())
            .graphql(&["query SourcesAll"], fixtures::SOURCES);
        sources(&Client::connect(&host).unwrap()).unwrap();
        assert_eq!(
            graphql_cookies(&host),
            [Some(format!("JSESSIONID={COOKIE}"))]
        );
    }

    #[test]
    fn a_303_with_no_session_anywhere_is_unreadable_not_a_wrong_password() {
        let host = simple_host()
            .exchange(Method::Get, &login_url(), &[], &page_without_cookie())
            .exchange(Method::Post, &form_url(), &[], &accepted_without_cookie());
        let failure = sources(&Client::connect(&host).unwrap()).unwrap_err();
        assert_eq!(message(failure), crate::error::UNREADABLE);
    }

    #[test]
    fn an_expired_session_signs_in_again_once() {
        let host = with_login_flow(simple_host())
            .exchange(
                Method::Post,
                GRAPHQL,
                &["query SourcesAll"],
                auth::SIMPLE_UNAUTHORIZED,
            )
            .graphql(&["query SourcesAll"], fixtures::SOURCES);
        sources(&Client::connect(&host).unwrap()).unwrap();
        let operations: Vec<String> = host
            .requests()
            .iter()
            .map(|request| {
                format!(
                    "{:?} {}",
                    request.method,
                    request.url.trim_start_matches(BASE)
                )
            })
            .collect();
        assert_eq!(
            operations,
            [
                "Get /login.html",
                "Post /login.html?redirect=%2F",
                "Post /api/graphql",
                "Get /login.html",
                "Post /login.html?redirect=%2F",
                "Post /api/graphql",
            ]
        );
    }

    #[test]
    fn a_rejected_stored_cookie_is_not_read_back_from_storage() {
        let identity = Config::load(&simple_host()).unwrap().identity();
        let host = with_login_flow(simple_host())
            .token("cookie", "stale.node0")
            .token_binding(&identity)
            .exchange(
                Method::Post,
                GRAPHQL,
                &["query SourcesAll"],
                auth::SIMPLE_UNAUTHORIZED,
            )
            .graphql(&["query SourcesAll"], fixtures::SOURCES);
        sources(&Client::connect(&host).unwrap()).unwrap();
        assert_eq!(
            graphql_cookies(&host),
            [
                Some("JSESSIONID=stale.node0".to_owned()),
                Some(format!("JSESSIONID={COOKIE}")),
            ]
        );
    }

    #[test]
    fn a_rotated_session_cookie_is_adopted_from_an_authorized_response() {
        let rotating = serde_json::json!({
            "status": 200,
            "headers": { "Set-Cookie": "JSESSIONID=rotated.node0; Path=/; HttpOnly" },
            "body": fixtures::SOURCES,
        })
        .to_string();
        let host = with_login_flow(simple_host()).exchange(
            Method::Post,
            GRAPHQL,
            &["query SourcesAll"],
            &rotating,
        );
        let client = Client::connect(&host).unwrap();
        sources(&client).unwrap();
        sources(&client).unwrap();
        assert_eq!(
            graphql_cookies(&host),
            [
                Some(format!("JSESSIONID={COOKIE}")),
                Some("JSESSIONID=rotated.node0".to_owned()),
            ]
        );
        assert_eq!(
            host.stored_token("cookie").as_deref(),
            Some("rotated.node0")
        );
    }

    #[test]
    fn native_images_reuse_a_newly_checked_session() {
        let host = with_login_flow(simple_host()).exchange(
            Method::Post,
            GRAPHQL,
            &["query AuthCheck"],
            auth::SIMPLE_AUTHORIZED,
        );
        let client = Client::connect(&host).unwrap();
        let headers = client.session().image_headers().unwrap();
        assert_eq!(
            headers,
            [("Cookie".to_owned(), format!("JSESSIONID={COOKIE}"))]
        );
        assert!(
            host.operations().is_empty(),
            "login itself checked the session"
        );
    }

    #[test]
    fn an_image_fetch_signs_in_again_when_the_session_has_lapsed() {
        let host = with_login_flow(simple_host())
            .exchange(
                Method::Post,
                GRAPHQL,
                &["query AuthCheck"],
                auth::SIMPLE_UNAUTHORIZED,
            )
            .exchange(
                Method::Post,
                GRAPHQL,
                &["query AuthCheck"],
                auth::SIMPLE_AUTHORIZED,
            );
        let client = Client::connect(&host).unwrap();
        client.session().image_headers().unwrap();
        host.set_now_ms(1_796_460_301_000);
        let headers = client.session().image_headers().unwrap();
        assert!(headers[0].1.starts_with("JSESSIONID="));
        let logins = host
            .requests()
            .iter()
            .filter(|r| r.url == login_url())
            .count();
        assert_eq!(logins, 2);
    }

    // ---- all modes ------------------------------------------------------------------------

    #[test]
    fn no_credential_ever_appears_in_a_url_or_an_error() {
        let secrets = [
            PASSWORD,
            USERNAME,
            "node01a2b3c4d5e6f7g8h9i0j1k2l3m",
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
        ];
        let mut texts = Vec::new();

        let cases: Vec<(FakeHost, &str)> = vec![
            (
                FakeHost::signed_in("basic_auth").exchange(
                    Method::Post,
                    GRAPHQL,
                    &[],
                    auth::BASIC_UNAUTHORIZED,
                ),
                "basic",
            ),
            (
                with_login_flow(simple_host()).exchange(
                    Method::Post,
                    GRAPHQL,
                    &[],
                    auth::SIMPLE_UNAUTHORIZED,
                ),
                "simple",
            ),
            (
                ui_host()
                    .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
                    .exchange(
                        Method::Post,
                        GRAPHQL,
                        &["mutation RefreshToken"],
                        auth::UI_REFRESH,
                    )
                    .exchange(
                        Method::Post,
                        GRAPHQL,
                        &["query SourcesAll"],
                        auth::UI_EXPIRED,
                    ),
                "ui",
            ),
            (
                ui_host().exchange(Method::Post, GRAPHQL, &[], auth::UI_LOGIN_REJECTED),
                "ui-rejected",
            ),
        ];
        for (host, label) in cases {
            let failure = sources(&Client::connect(&host).unwrap()).unwrap_err();
            texts.push(format!("{label}: {}", message(failure)));
            assert_not_in_urls(&host, &secrets);
        }
        for text in texts {
            for secret in secrets {
                assert!(!text.contains(secret), "{text}");
            }
        }
    }

    #[test]
    fn credentials_are_never_printed() {
        let host = ui_host();
        let config = Config::load(&host).unwrap();
        let printed = format!("{config:?}");
        assert!(!printed.contains(PASSWORD), "{printed}");
    }
}
