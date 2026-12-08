//! Test support: a scripted [`Host`] and the Suwayomi responses the tests replay.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use ito_rs::net::NetResponse;
use ito_rs::{Error, Result};

use crate::host::{Host, HttpRequest, Method, SessionMemory};

/// The server URL [`FakeHost::configured`] sets.
pub const BASE: &str = "http://suwayomi.test:4567";
/// The GraphQL endpoint of [`BASE`].
pub const GRAPHQL: &str = "http://suwayomi.test:4567/api/graphql";
/// The username and password [`FakeHost::signed_in`] sets. Synthetic.
pub const USERNAME: &str = "reader";
pub const PASSWORD: &str = "synthetic-password-1";

macro_rules! fixtures {
    ($($name:ident => $file:literal),+ $(,)?) => {
        $(pub const $name: &str = include_str!(concat!("../tests/fixtures/", $file));)+
    };
}

/// Responses captured from a Suwayomi-Server v2.4.2373 (`ghcr.io/suwayomi/suwayomi-server`).
///
/// The server held the built-in Local source with three synthetic series (Alpha, Beta and
/// Gamma: folder chapters, CBZ chapters and a details file), two categories, read history,
/// and the MangaDex extension, whose English source supplies the real paging, filters,
/// details and pages. Three throwaway servers set to `basic_auth`, `simple_login` and
/// `ui_login` supplied the sign-in exchanges. Tokens and session cookies are replaced by
/// synthetic values of the same shape, Java stack traces are cut after the exception line, and
/// the third-party text of the MangaDex titles (titles, authors, scanlators, synopses, web
/// addresses, package names) is replaced by synthetic text of the same shape. Nothing else is
/// edited.
pub mod fixtures {
    fixtures! {
        PROBE => "probe.json",
        SOURCES => "sources.json",
        SOURCES_ALL => "sources_all.json",
        CATEGORIES => "categories.json",
        LIBRARY_PAGE => "library_page.json",
        LIBRARY_CATEGORY => "library_category.json",
        LIBRARY_UNCATEGORISED => "library_uncategorised.json",
        HISTORY_PAGE => "history_page.json",
        UPDATES_PAGE => "updates_page.json",
        BROWSE_LOCAL_POPULAR => "browse_local_popular.json",
        BROWSE_LOCAL_LATEST => "browse_local_latest.json",
        BROWSE_LOCAL_SEARCH => "browse_local_search.json",
        BROWSE_MD_POPULAR_P1 => "browse_md_popular_p1.json",
        BROWSE_MD_POPULAR_P2 => "browse_md_popular_p2.json",
        BROWSE_MD_SEARCH => "browse_md_search.json",
        BROWSE_MD_FILTERED => "browse_md_filtered.json",
        DETAIL_LOCAL_BETA => "detail_local_beta.json",
        DETAIL_MD => "detail_md.json",
        DETAIL_MD_UNINITIALIZED => "detail_md_uninitialized.json",
        CHAPTERS_LOCAL_BETA => "chapters_local_beta.json",
        CHAPTERS_MD => "chapters_md.json",
        REFRESH => "refresh.json",
        PAGES_LOCAL => "pages_local.json",
        PAGES_LOCAL_WEBP => "pages_local_webp.json",
        PAGES_MD => "pages_md.json",
        FILTERS_MD => "filters_md.json",
        FILTERS_LOCAL => "filters_local.json",
        FILTERS_MISSING_SOURCE => "filters_missing_source.json",
        CHAPTER_OWNER_READ => "chapter_owner_read.json",
        CHAPTER_OWNER_UNREAD => "chapter_owner_unread.json",
        MARK_READ_OK => "mark_read_ok.json",
        MARK_READ_ALREADY => "mark_read_already.json",
        BATCH_SEARCH => "batch_search.json",
        BATCH_MIXED => "batch_mixed.json",
        ERR_MANGA_MISSING => "err_manga_missing.json",
        ERR_CHAPTER_MISSING => "err_chapter_missing.json",
        ERR_UPDATE_CHAPTER_MISSING => "err_update_chapter_missing.json",
        ERR_VALIDATION => "err_validation.json",
        ERR_UNKNOWN_SOURCE => "err_unknown_source.json",
        ERR_FILTER_POSITION => "err_filter_position.json",
        ERR_FILTER_KIND => "err_filter_kind.json",
        ERR_PAGES_MISSING => "err_pages_missing.json",
    }

    /// Whole HTTP exchanges (status, headers, body) of the sign-in flows.
    pub mod auth {
        fixtures! {
            BASIC_UNAUTHORIZED => "basic_unauthorized.json",
            BASIC_AUTHORIZED => "basic_authorized.json",
            SIMPLE_LOGIN_PAGE => "simple_login_page.json",
            SIMPLE_LOGIN_ACCEPTED => "simple_login_accepted.json",
            SIMPLE_LOGIN_REJECTED => "simple_login_rejected.json",
            SIMPLE_UNAUTHORIZED => "simple_unauthorized.json",
            SIMPLE_AUTHORIZED => "simple_authorized.json",
            UI_LOGIN => "ui_login.json",
            UI_LOGIN_REJECTED => "ui_login_rejected.json",
            UI_REFRESH => "ui_refresh.json",
            UI_REFRESH_REJECTED => "ui_refresh_rejected.json",
            UI_AUTHORIZED => "ui_authorized.json",
            UI_EXPIRED => "ui_expired.json",
        }
    }
}

/// The text of a plugin error (an [`Error`] or a [`crate::error::Failure`]), which must be one
/// carrying a sentence.
pub fn message(error: impl Into<Error>) -> String {
    match error.into() {
        Error::Host(message)
        | Error::NeedsSetup(message)
        | Error::Unauthorized(message)
        | Error::Net(message)
        | Error::Server(message)
        | Error::NotFound(message) => message,
        other => panic!("expected an error with a sentence, got {other:?}"),
    }
}

/// A whole HTTP response, as the sign-in fixtures store it.
#[derive(Debug, Clone)]
pub struct Exchange {
    pub status: i32,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Exchange {
    pub fn parse(fixture: &str) -> Self {
        let value: serde_json::Value = serde_json::from_str(fixture).expect("a JSON exchange");
        Self {
            status: value["status"].as_i64().expect("a status") as i32,
            headers: value["headers"]
                .as_object()
                .expect("headers")
                .iter()
                .map(|(name, value)| (name.clone(), value.as_str().expect("a header").to_owned()))
                .collect(),
            body: value["body"].as_str().expect("a body").to_owned(),
        }
    }
}

enum Outcome {
    Respond {
        status: i32,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// The host could not make the request at all.
    Fail,
}

struct Route {
    method: Method,
    url: String,
    /// Every needle must occur in the request body.
    needles: Vec<String>,
    /// Served in order; the last one repeats.
    outcomes: Vec<Outcome>,
    served: Cell<usize>,
}

/// A [`Host`] with stored settings and canned responses. It records every request it gets
/// and panics on one nothing was scripted for, so a test fails loudly on an unexpected call.
pub struct FakeHost {
    settings: RefCell<HashMap<String, String>>,
    secret_writes: RefCell<Vec<String>>,
    secret_removals: RefCell<Vec<String>>,
    routes: RefCell<Vec<Route>>,
    requests: RefCell<Vec<HttpRequest>>,
    languages: RefCell<Vec<String>>,
    memory: RefCell<SessionMemory>,
    now_ms: Cell<i64>,
}

impl FakeHost {
    /// No settings and no routes: a freshly installed plugin.
    pub fn new() -> Self {
        Self {
            settings: RefCell::default(),
            secret_writes: RefCell::default(),
            secret_removals: RefCell::default(),
            routes: RefCell::default(),
            requests: RefCell::default(),
            languages: RefCell::new(vec!["en".to_owned()]),
            memory: RefCell::default(),
            now_ms: Cell::new(1_796_460_000_000),
        }
    }

    pub fn set_now_ms(&self, now_ms: i64) {
        self.now_ms.set(now_ms);
    }

    /// A server URL and no sign-in.
    pub fn configured() -> Self {
        Self::new().setting("server_url", BASE)
    }

    /// A server URL and a sign-in mode with a username and password.
    pub fn signed_in(mode: &str) -> Self {
        Self::configured()
            .setting("auth_mode", mode)
            .setting("username", USERNAME)
            .setting("password", PASSWORD)
    }

    pub fn setting(self, key: &str, value: &str) -> Self {
        self.set_setting(key, value);
        self
    }

    /// Changes a setting mid-test, as the user does in Ito's settings screen.
    pub fn set_setting(&self, key: &str, value: &str) {
        self.settings
            .borrow_mut()
            .insert(key.to_owned(), value.to_owned());
    }

    /// The value a stored setting or token has now.
    pub fn stored(&self, key: &str) -> Option<String> {
        self.settings.borrow().get(key).cloned()
    }

    /// Keys the plugin stored with `set_secret`, in order.
    pub fn secret_writes(&self) -> Vec<String> {
        self.secret_writes.borrow().clone()
    }

    /// Seeds the atomic secret envelope in tests.
    pub fn token(self, key: &str, value: &str) -> Self {
        let mut envelope = self.stored("token.session.v1")
            .map(|raw| serde_json::from_str::<serde_json::Value>(&raw).expect("test envelope"))
            .unwrap_or_else(|| serde_json::json!({
                "identity": crate::settings::Config::load(&self).expect("configured test").identity(),
                "refresh": null, "access": null, "cookie": null, "valid_until_ms": 0
            }));
        envelope[key] = serde_json::json!(value);
        self.set_setting("token.session.v1", &envelope.to_string());
        self
    }

    pub fn token_binding(self, identity: &str) -> Self {
        self.token("identity", identity)
    }

    pub fn stored_token(&self, key: &str) -> Option<String> {
        self.stored("token.session.v1").and_then(|raw| {
            serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|value| {
                    value
                        .get(key)
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
        })
    }

    /// Keys the plugin removed with `remove_secret`, in order.
    pub fn secret_removals(&self) -> Vec<String> {
        self.secret_removals.borrow().clone()
    }

    pub fn preferred(self, languages: &[&str]) -> Self {
        *self.languages.borrow_mut() = languages.iter().map(|code| (*code).to_owned()).collect();
        self
    }

    fn add_route(&self, method: Method, url: &str, needles: &[&str], outcome: Outcome) {
        let mut routes = self.routes.borrow_mut();
        let existing = routes.iter_mut().find(|route| {
            route.method == method
                && route.url == url
                && route
                    .needles
                    .iter()
                    .map(String::as_str)
                    .eq(needles.iter().copied())
        });
        match existing {
            Some(route) => route.outcomes.push(outcome),
            None => routes.push(Route {
                method,
                url: url.to_owned(),
                needles: needles.iter().map(|needle| (*needle).to_owned()).collect(),
                outcomes: vec![outcome],
                served: Cell::new(0),
            }),
        }
    }

    /// Answers `method url` whose body contains every needle. Answering the same request
    /// again queues a further response; they are served in order and the last one repeats.
    pub fn respond(
        self,
        method: Method,
        url: &str,
        needles: &[&str],
        status: i32,
        body: impl AsRef<[u8]>,
    ) -> Self {
        self.add_route(
            method,
            url,
            needles,
            Outcome::Respond {
                status,
                headers: Vec::new(),
                body: body.as_ref().to_vec(),
            },
        );
        self
    }

    /// Answers with a captured whole response.
    pub fn exchange(self, method: Method, url: &str, needles: &[&str], fixture: &str) -> Self {
        let exchange = Exchange::parse(fixture);
        self.add_route(
            method,
            url,
            needles,
            Outcome::Respond {
                status: exchange.status,
                headers: exchange.headers,
                body: exchange.body.into_bytes(),
            },
        );
        self
    }

    /// Answers a GraphQL POST whose body contains every needle with HTTP 200.
    pub fn graphql(self, needles: &[&str], body: impl AsRef<[u8]>) -> Self {
        self.respond(Method::Post, GRAPHQL, needles, 200, body)
    }

    /// Makes `method url` fail the way a dead connection does.
    pub fn fail(self, method: Method, url: &str, needles: &[&str]) -> Self {
        self.add_route(method, url, needles, Outcome::Fail);
        self
    }

    /// Every request sent so far, oldest first.
    pub fn requests(&self) -> Vec<HttpRequest> {
        self.requests.borrow().clone()
    }

    /// The decoded JSON bodies of the GraphQL requests sent so far, oldest first.
    pub fn graphql_bodies(&self) -> Vec<serde_json::Value> {
        self.requests()
            .iter()
            .filter(|request| request.url == GRAPHQL)
            .map(body_json)
            .collect()
    }

    /// The names of the operations sent so far (`query Probe`, …), one per GraphQL request
    /// or per element of a batch.
    pub fn operations(&self) -> Vec<String> {
        let mut names = Vec::new();
        for body in self.graphql_bodies() {
            let elements = match &body {
                serde_json::Value::Array(items) => items.clone(),
                single => vec![single.clone()],
            };
            for element in elements {
                let text = element["query"].as_str().unwrap_or_default();
                let mut words = text.split_whitespace();
                let kind = words.next().unwrap_or_default();
                let name = words
                    .next()
                    .unwrap_or_default()
                    .split(['(', '{'])
                    .next()
                    .unwrap_or_default();
                names.push(format!("{kind} {name}"));
            }
        }
        names
    }

    pub fn memory(&self) -> std::cell::Ref<'_, SessionMemory> {
        self.memory.borrow()
    }
}

/// The decoded JSON body of a request.
pub fn body_json(request: &HttpRequest) -> serde_json::Value {
    serde_json::from_slice(request.body.as_deref().expect("request has a body"))
        .expect("the body is JSON")
}

/// The value of a request header, by case-insensitive name.
pub fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Panics when any recorded request URL contains one of `secrets`.
pub fn assert_not_in_urls(host: &FakeHost, secrets: &[&str]) {
    for request in host.requests() {
        for secret in secrets {
            assert!(
                !request.url.contains(secret),
                "a credential appeared in a {:?} request URL",
                request.method
            );
        }
    }
}

impl Host for FakeHost {
    fn now_ms(&self) -> i64 {
        self.now_ms.get()
    }

    fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self.settings.borrow().get(key).cloned())
    }

    fn set_secret(&self, key: &str, value: &str) {
        self.secret_writes.borrow_mut().push(key.to_owned());
        self.settings
            .borrow_mut()
            .insert(key.to_owned(), value.to_owned());
    }

    fn remove_secret(&self, key: &str) {
        self.secret_removals.borrow_mut().push(key.to_owned());
        self.settings.borrow_mut().remove(key);
    }

    fn preferred_languages(&self) -> Vec<String> {
        self.languages.borrow().clone()
    }

    fn send(&self, request: &HttpRequest) -> Result<NetResponse> {
        self.requests.borrow_mut().push(request.clone());
        let body = String::from_utf8_lossy(request.body.as_deref().unwrap_or_default());
        let routes = self.routes.borrow();
        let route = routes.iter().find(|route| {
            route.method == request.method
                && route.url == request.url
                && route
                    .needles
                    .iter()
                    .all(|needle| body.contains(needle.as_str()))
        });
        let Some(route) = route else {
            panic!(
                "unscripted request: {:?} {} (body starts {:?})",
                request.method,
                request.url,
                body.chars().take(60).collect::<String>()
            );
        };
        let index = route.served.get().min(route.outcomes.len() - 1);
        route.served.set(route.served.get() + 1);
        match &route.outcomes[index] {
            Outcome::Fail => Err(Error::Net("the host could not connect".to_owned())),
            Outcome::Respond {
                status,
                headers,
                body,
            } => Ok(NetResponse {
                status: *status,
                headers: headers.iter().cloned().collect(),
                body: body.clone(),
            }),
        }
    }

    fn with_memory<R>(&self, f: impl FnOnce(&mut SessionMemory) -> R) -> R {
        f(&mut self.memory.borrow_mut())
    }
}
