//! Test support: a scripted [`Host`] and the Kavita responses the tests replay.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

use ito_rs::net::NetResponse;
use ito_rs::{Error, Result};

use crate::host::{Host, HttpRequest, Method, TextMode};

/// The server URL [`FakeHost::configured`] sets.
pub const BASE: &str = "https://kavita.test";

/// The API key [`FakeHost::configured`] sets.
pub const KEY: &str = "test-api-key";

/// Responses captured from Kavita 0.9.1.4 (`jvmilazz0/kavita`) on a disposable server and
/// replayed as they came, with every key and token replaced by a marker no real one has.
///
/// The server held three libraries (Manga, Books, Comics) and six series: Alpha and Beta
/// (archives, one volume file per volume), Delta (loose chapters `c001` to `c002.5`, a volume of
/// chapters 10 and 11, and a special), Gamma (an archive), Harbor Notes (two EPUB volumes) and
/// Pdf Sample. The `reader` account had Alpha v01 on page 2, Beta v01 read and Delta chapter 1 on
/// page 1; Beta and Gamma were on its Want to Read list; it owned the collection `Favorites`
/// (Alpha, Beta) and the reading list `Night Reads` (Delta), and the administrator shared the
/// collection `Staff Picks` and the reading list `Admin Queue`.
pub mod fixtures {
    pub const ACCOUNT_ADMIN: &str = include_str!("../tests/fixtures/account_admin.json");
    pub const ACCOUNT_READ_ONLY: &str = include_str!("../tests/fixtures/account_read_only.json");
    pub const ACCOUNT_READER: &str = include_str!("../tests/fixtures/account_reader.json");
    pub const AUTH_KEYS: &str = include_str!("../tests/fixtures/auth_keys.json");
    pub const AUTHKEY_EXPIRES: &str = include_str!("../tests/fixtures/authkey_expires.json");
    pub const CHAPTER_1: &str = include_str!("../tests/fixtures/chapter_1.json");
    pub const CHAPTER_17: &str = include_str!("../tests/fixtures/chapter_17.json");
    pub const CHAPTER_INFO_1: &str = include_str!("../tests/fixtures/chapter_info_1.json");
    pub const COLLECTION_6: &str = include_str!("../tests/fixtures/collection_6.json");
    pub const COLLECTION_SERIES: &str = include_str!("../tests/fixtures/collection_series.json");
    pub const COLLECTIONS_OF_SERIES_1: &str =
        include_str!("../tests/fixtures/collections_of_series_1.json");
    pub const COLLECTIONS_OWNED: &str = include_str!("../tests/fixtures/collections_owned.json");
    pub const COLLECTIONS_VISIBLE: &str =
        include_str!("../tests/fixtures/collections_visible.json");
    pub const DETAIL_1: &str = include_str!("../tests/fixtures/detail_1.json");
    pub const DETAIL_4: &str = include_str!("../tests/fixtures/detail_4.json");
    pub const DETAIL_5: &str = include_str!("../tests/fixtures/detail_5.json");
    pub const DETAIL_6: &str = include_str!("../tests/fixtures/detail_6.json");
    pub const LIBRARIES: &str = include_str!("../tests/fixtures/libraries.json");
    pub const LOGIN: &str = include_str!("../tests/fixtures/login.json");
    pub const METADATA_1: &str = include_str!("../tests/fixtures/metadata_1.json");
    pub const METADATA_2: &str = include_str!("../tests/fixtures/metadata_2.json");
    pub const ON_DECK: &str = include_str!("../tests/fixtures/on_deck.json");
    pub const PLUGIN_AUTHENTICATE: &str =
        include_str!("../tests/fixtures/plugin_authenticate.json");
    pub const READING_LIST_2: &str = include_str!("../tests/fixtures/reading_list_2.json");
    pub const READING_LIST_ITEMS: &str = include_str!("../tests/fixtures/reading_list_items.json");
    pub const READING_LISTS: &str = include_str!("../tests/fixtures/reading_lists.json");
    pub const RECENTLY_ADDED: &str = include_str!("../tests/fixtures/recently_added.json");
    pub const RECENTLY_UPDATED: &str = include_str!("../tests/fixtures/recently_updated.json");
    pub const SERIES_1: &str = include_str!("../tests/fixtures/series_1.json");
    pub const SERIES_PAGE: &str = include_str!("../tests/fixtures/series_page.json");
    pub const SERIES_SEARCH_ALPHA: &str =
        include_str!("../tests/fixtures/series_search_alpha.json");
    pub const SERVER_INFO: &str = include_str!("../tests/fixtures/server_info.json");
    pub const SERVER_JOBS: &str = include_str!("../tests/fixtures/server_jobs.json");
    pub const SERVER_STATS: &str = include_str!("../tests/fixtures/server_stats.json");
    pub const WANT_TO_READ: &str = include_str!("../tests/fixtures/want_to_read.json");
    pub const BOOK_PAGE_IMAGE: &str = include_str!("../tests/fixtures/book_page_image.html");
    pub const BOOK_PAGE_TEXT: &str = include_str!("../tests/fixtures/book_page_text.html");
    /// The marker standing in for every key and token in the fixtures.
    pub const SECRET_MARKER: &str = "REDACTED-NOT-A-REAL-KEY";
}

/// The `Pagination` header Kavita sends with a list.
pub fn pagination(current: i64, per_page: i64, total: i64, pages: i64) -> String {
    format!(
        r#"{{"currentPage":{current},"itemsPerPage":{per_page},"totalItems":{total},"totalPages":{pages}}}"#
    )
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

/// One scripted answer: a status, its headers and its body.
type Turn = (i32, HashMap<String, String>, Vec<u8>);

enum Outcome {
    Respond {
        status: i32,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    },
    /// The same request answered differently each time, in order; the last answer repeats.
    /// A read, a write and the read that checks it need this.
    Sequence(RefCell<VecDeque<Turn>>),
    /// The host could not make the request at all.
    Fail,
}

struct Route {
    method: Method,
    url: String,
    /// When set, only a request whose body contains this text matches.
    body_contains: Option<String>,
    /// When set, only a request carrying exactly this header matches.
    header: Option<(String, String)>,
    outcome: Outcome,
}

/// A [`Host`] with stored settings and canned responses. It records every request it gets
/// and panics on one nothing was scripted for, so a test fails loudly on an unexpected call.
pub struct FakeHost {
    settings: RefCell<HashMap<String, String>>,
    routes: RefCell<Vec<Route>>,
    requests: RefCell<Vec<HttpRequest>>,
}

impl FakeHost {
    /// No settings and no routes: a freshly installed plugin.
    pub fn new() -> Self {
        Self {
            settings: RefCell::default(),
            routes: RefCell::default(),
            requests: RefCell::default(),
        }
    }

    /// A server URL and an API key, the minimum for the plugin to work.
    pub fn configured() -> Self {
        Self::new()
            .setting("server_url", BASE)
            .setting("api_key", KEY)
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

    /// A secret the plugin stored for itself, if any.
    pub fn secret(&self, key: &str) -> Option<String> {
        self.settings.borrow().get(key).cloned()
    }

    /// Answers `method url` with `status` and `body`. A later route for the same request
    /// replaces an earlier one.
    pub fn respond(self, method: Method, url: &str, status: i32, body: impl AsRef<[u8]>) -> Self {
        self.add_response(method, url, status, body);
        self
    }

    pub fn add_response(&self, method: Method, url: &str, status: i32, body: impl AsRef<[u8]>) {
        self.add_route(
            method,
            url,
            Outcome::Respond {
                status,
                headers: HashMap::new(),
                body: body.as_ref().to_vec(),
            },
        );
    }

    /// Answers `method {BASE}{path}` with a captured response.
    pub fn json(self, method: Method, path: &str, fixture: &str) -> Self {
        self.respond(method, &format!("{BASE}{path}"), 200, fixture)
    }

    /// Answers `method {BASE}{path}` with a captured list and the `Pagination` header Kavita sent
    /// with it.
    pub fn paged(self, method: Method, path: &str, fixture: &str, pagination: &str) -> Self {
        self.add_route(
            method,
            &format!("{BASE}{path}"),
            Outcome::Respond {
                status: 200,
                headers: HashMap::from([("Pagination".to_owned(), pagination.to_owned())]),
                body: fixture.as_bytes().to_vec(),
            },
        );
        self
    }

    /// Answers `method url` with `status` and `body`, but only for a request whose body contains
    /// `needle`: the same endpoint answers differently for different queries.
    pub fn respond_to_body(
        self,
        method: Method,
        url: &str,
        needle: &str,
        status: i32,
        body: impl AsRef<[u8]>,
    ) -> Self {
        self.routes.borrow_mut().push(Route {
            method,
            url: url.to_owned(),
            body_contains: Some(needle.to_owned()),
            header: None,
            outcome: Outcome::Respond {
                status,
                headers: HashMap::new(),
                body: body.as_ref().to_vec(),
            },
        });
        self
    }

    /// Answers `method url` with `status` only for a request carrying `header`: the same
    /// endpoint answers a key and a JWT differently.
    pub fn respond_with_header(
        self,
        method: Method,
        url: &str,
        header: (&str, &str),
        status: i32,
        body: impl AsRef<[u8]>,
    ) -> Self {
        self.routes.borrow_mut().push(Route {
            method,
            url: url.to_owned(),
            body_contains: None,
            header: Some((header.0.to_owned(), header.1.to_owned())),
            outcome: Outcome::Respond {
                status,
                headers: HashMap::new(),
                body: body.as_ref().to_vec(),
            },
        });
        self
    }

    /// Answers `method url` with each of `responses` in turn, then keeps repeating the last.
    pub fn respond_in_turn(self, method: Method, url: &str, responses: &[(i32, &str)]) -> Self {
        assert!(!responses.is_empty(), "a sequence needs an answer");
        let queue = responses
            .iter()
            .map(|(status, body)| (*status, HashMap::new(), body.as_bytes().to_vec()))
            .collect();
        self.add_route(method, url, Outcome::Sequence(RefCell::new(queue)));
        self
    }

    /// Answers `method {BASE}{path}` with each list in turn, each with the `Pagination` header
    /// that goes with it, then keeps repeating the last.
    pub fn paged_in_turn(self, method: Method, path: &str, responses: &[(&str, String)]) -> Self {
        assert!(!responses.is_empty(), "a sequence needs an answer");
        let queue = responses
            .iter()
            .map(|(body, pagination)| {
                (
                    200,
                    HashMap::from([("Pagination".to_owned(), pagination.clone())]),
                    body.as_bytes().to_vec(),
                )
            })
            .collect();
        self.add_route(
            method,
            &format!("{BASE}{path}"),
            Outcome::Sequence(RefCell::new(queue)),
        );
        self
    }

    /// Makes `method url` fail the way a dead connection does.
    pub fn fail(self, method: Method, url: &str) -> Self {
        self.add_route(method, url, Outcome::Fail);
        self
    }

    fn add_route(&self, method: Method, url: &str, outcome: Outcome) {
        self.routes.borrow_mut().push(Route {
            method,
            url: url.to_owned(),
            body_contains: None,
            header: None,
            outcome,
        });
    }

    /// Every request sent so far, oldest first.
    pub fn requests(&self) -> Vec<HttpRequest> {
        self.requests.borrow().clone()
    }

    /// Every request sent so far as `METHOD path`, without the server URL.
    pub fn calls(&self) -> Vec<String> {
        self.requests
            .borrow()
            .iter()
            .map(|request| {
                format!(
                    "{:?} {}",
                    request.method,
                    request.url.trim_start_matches(BASE)
                )
            })
            .collect()
    }
}

/// The value of header `name` on a recorded request.
pub fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

impl Host for FakeHost {
    fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self.settings.borrow().get(key).cloned())
    }

    fn store_secret(&self, key: &str, value: &str) {
        self.set_setting(key, value);
    }

    fn forget_secret(&self, key: &str) {
        self.settings.borrow_mut().remove(key);
    }

    fn send(&self, request: &HttpRequest) -> Result<NetResponse> {
        self.requests.borrow_mut().push(request.clone());
        let routes = self.routes.borrow();
        let route = routes
            .iter()
            .rev()
            .find(|route| {
                route.method == request.method
                    && route.url == request.url
                    && route.body_contains.as_ref().is_none_or(|needle| {
                        request
                            .body
                            .as_deref()
                            .is_some_and(|body| String::from_utf8_lossy(body).contains(needle))
                    })
                    && route
                        .header
                        .as_ref()
                        .is_none_or(|(name, value)| header(request, name) == Some(value.as_str()))
            })
            .unwrap_or_else(|| {
                panic!("no route scripted for {:?} {}", request.method, request.url)
            });
        match &route.outcome {
            Outcome::Respond {
                status,
                headers,
                body,
            } => Ok(NetResponse {
                status: *status,
                headers: headers.clone(),
                body: body.clone(),
            }),
            Outcome::Sequence(queue) => {
                let mut queue = queue.borrow_mut();
                let (status, headers, body) = if queue.len() > 1 {
                    queue.pop_front().expect("a scripted answer")
                } else {
                    queue.front().cloned().expect("a scripted answer")
                };
                Ok(NetResponse {
                    status,
                    headers,
                    body,
                })
            }
            // As the SDK reports a request the host couldn't make.
            Outcome::Fail => Err(Error::Net("connection failed".to_owned())),
        }
    }

    fn decode_entities(&self, text: &str, _mode: TextMode) -> Result<String> {
        // The few entities the tests use; the real host decodes them all.
        let mut out = String::new();
        let mut rest = text;
        while let Some(at) = rest.find('&') {
            out.push_str(&rest[..at]);
            rest = &rest[at..];
            let Some(end) = rest.find(';') else { break };
            let entity = &rest[1..end];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "nbsp" => Some('\u{a0}'),
                "mdash" => Some('\u{2014}'),
                _ => entity
                    .strip_prefix('#')
                    .and_then(|number| number.parse::<u32>().ok())
                    .and_then(char::from_u32),
            };
            match decoded {
                Some(c) => {
                    out.push(c);
                    rest = &rest[end + 1..];
                }
                None => {
                    out.push('&');
                    rest = &rest[1..];
                }
            }
        }
        out.push_str(rest);
        Ok(out)
    }
}
