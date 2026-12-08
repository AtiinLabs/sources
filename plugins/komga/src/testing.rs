//! Test support: a scripted [`Host`] and the Komga responses the tests replay.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

use ito_rs::net::NetResponse;
use ito_rs::{Error, Result};

use crate::host::{Host, HttpRequest, Method};

/// The server URL [`FakeHost::configured`] sets.
pub const BASE: &str = "https://komga.test";

/// Responses captured from a Komga 1.29.1 server (`gotson/komga`) and replayed as they came.
///
/// The server held four series: Night Harbor, Paper Lanterns and Glass Orchard (image
/// archives) and Vertical Rain (an archive, a text EPUB, an image EPUB, a file Komga could not
/// read, and a PDF), plus a series and a book that were deleted from disk after a first
/// scan, so Komga flags them `deleted`. Metadata was filled in through Komga's own API and
/// some books were read, so every status, reading direction and read state appears.
pub mod fixtures {
    pub const LIBRARIES: &str = include_str!("../tests/fixtures/libraries.json");
    pub const SERIES_LIST: &str = include_str!("../tests/fixtures/series_list.json");
    pub const SERIES_LIST_FIRST_PAGE: &str =
        include_str!("../tests/fixtures/series_list_first_page.json");
    /// The same kind of response from a library nobody has edited: empty strings throughout.
    pub const SERIES_LIST_PLAIN: &str = include_str!("../tests/fixtures/series_list_plain.json");
    pub const SERIES_SEARCH_HARBOR: &str =
        include_str!("../tests/fixtures/series_search_harbor.json");
    pub const SERIES_NIGHT_HARBOR: &str =
        include_str!("../tests/fixtures/series_night_harbor.json");
    pub const SERIES_NEW: &str = include_str!("../tests/fixtures/series_new.json");
    pub const SERIES_UPDATED: &str = include_str!("../tests/fixtures/series_updated.json");
    pub const BOOKS_NIGHT_HARBOR: &str = include_str!("../tests/fixtures/books_night_harbor.json");
    pub const BOOKS_VERTICAL_RAIN: &str =
        include_str!("../tests/fixtures/books_vertical_rain.json");
    pub const BOOKS_PAPER_LANTERNS: &str =
        include_str!("../tests/fixtures/books_paper_lanterns.json");
    pub const BOOKS_IN_PROGRESS: &str = include_str!("../tests/fixtures/books_in_progress.json");
    pub const BOOKS_ONDECK: &str = include_str!("../tests/fixtures/books_ondeck.json");
    pub const PAGES_NIGHT_HARBOR_V01: &str =
        include_str!("../tests/fixtures/pages_night_harbor_v01.json");

    /// Komga 1.30.2 on a disposable server holding three synthetic series of three five-page
    /// archives each. Alpha v01 is on page 2, Alpha v02 is read and Alpha v03 is unread; Beta
    /// v01 is on page 1 and Gamma has no progress at all.
    pub const PLATFORM_BOOK_IN_PROGRESS: &str =
        include_str!("../tests/fixtures/platform_book_in_progress.json");
    pub const PLATFORM_BOOK_COMPLETED: &str =
        include_str!("../tests/fixtures/platform_book_completed.json");
    pub const PLATFORM_BOOK_UNREAD: &str =
        include_str!("../tests/fixtures/platform_book_unread.json");
    pub const PLATFORM_BOOKS_ALPHA: &str =
        include_str!("../tests/fixtures/platform_books_alpha.json");
    pub const PLATFORM_SERIES_LIST: &str =
        include_str!("../tests/fixtures/platform_series_list.json");
    pub const PLATFORM_LIBRARIES: &str = include_str!("../tests/fixtures/platform_libraries.json");

    /// Komga 1.30.2 on a second disposable server: an administrator and a plain user, two
    /// collections (`Favorites`, `Weekend`), a read list over two Alpha books, two API keys
    /// (their secret values replaced by a marker no real key has) and `/actuator/info`. The
    /// restricted listing is what a user who may not see one series gets: `Mixed` holds an
    /// Alpha and a Beta series, and shows `filtered` with only Alpha.
    pub const USER_ADMIN: &str = include_str!("../tests/fixtures/user_admin.json");
    pub const USER_STANDARD: &str = include_str!("../tests/fixtures/user_standard.json");
    pub const COLLECTIONS: &str = include_str!("../tests/fixtures/collections.json");
    pub const COLLECTIONS_RESTRICTED: &str =
        include_str!("../tests/fixtures/collections_restricted.json");
    pub const COLLECTION_SERIES: &str = include_str!("../tests/fixtures/collection_series.json");
    pub const READLISTS: &str = include_str!("../tests/fixtures/readlists.json");
    pub const READLIST_BOOKS: &str = include_str!("../tests/fixtures/readlist_books.json");
    pub const API_KEYS: &str = include_str!("../tests/fixtures/api_keys.json");
    pub const SERVER_INFO: &str = include_str!("../tests/fixtures/server_info.json");
    /// The marker standing in for each API key's secret value in [`API_KEYS`].
    pub const API_KEY_SECRET: &str = "REDACTED-NOT-A-REAL-KEY";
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

enum Outcome {
    Respond {
        status: i32,
        body: Vec<u8>,
    },
    /// The same request answered differently each time, in order; the last answer repeats.
    /// A read, a write and the read that checks it need this.
    Sequence(RefCell<VecDeque<(i32, Vec<u8>)>>),
    /// Answered in order, once each; every request after that cannot be made at all, as when
    /// the server goes away right after a write.
    SequenceThenFail(RefCell<VecDeque<(i32, Vec<u8>)>>),
    /// The host could not make the request at all.
    Fail,
}

struct Route {
    method: Method,
    url: String,
    /// When set, only a request whose body contains this text matches.
    body_contains: Option<String>,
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
            .setting("api_key", "test-api-key")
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
                body: body.as_ref().to_vec(),
            },
        );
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
            outcome: Outcome::Respond {
                status,
                body: body.as_ref().to_vec(),
            },
        });
        self
    }

    /// Answers `method {BASE}{path}` with a captured response.
    pub fn json(self, method: Method, path: &str, fixture: &str) -> Self {
        self.respond(method, &format!("{BASE}{path}"), 200, fixture)
    }

    /// Answers `method url` with each of `responses` in turn, then keeps repeating the last.
    pub fn respond_in_turn(self, method: Method, url: &str, responses: &[(i32, &str)]) -> Self {
        assert!(!responses.is_empty(), "a sequence needs an answer");
        let queue = responses
            .iter()
            .map(|(status, body)| (*status, body.as_bytes().to_vec()))
            .collect();
        self.add_route(method, url, Outcome::Sequence(RefCell::new(queue)));
        self
    }

    /// Answers `method url` with each of `responses` once, in order, then fails the way a dead
    /// connection does.
    pub fn respond_then_fail(self, method: Method, url: &str, responses: &[(i32, &str)]) -> Self {
        let queue = responses
            .iter()
            .map(|(status, body)| (*status, body.as_bytes().to_vec()))
            .collect();
        self.add_route(method, url, Outcome::SequenceThenFail(RefCell::new(queue)));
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
            outcome,
        });
    }

    /// Every request sent so far, oldest first.
    pub fn requests(&self) -> Vec<HttpRequest> {
        self.requests.borrow().clone()
    }
}

impl Host for FakeHost {
    fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self.settings.borrow().get(key).cloned())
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
            })
            .unwrap_or_else(|| {
                panic!("no route scripted for {:?} {}", request.method, request.url)
            });
        match &route.outcome {
            Outcome::Respond { status, body } => Ok(NetResponse {
                status: *status,
                headers: HashMap::new(),
                body: body.clone(),
            }),
            Outcome::Sequence(queue) => {
                let mut queue = queue.borrow_mut();
                let (status, body) = if queue.len() > 1 {
                    queue.pop_front().expect("a scripted answer")
                } else {
                    queue.front().cloned().expect("a scripted answer")
                };
                Ok(NetResponse {
                    status,
                    headers: HashMap::new(),
                    body,
                })
            }
            Outcome::SequenceThenFail(queue) => match queue.borrow_mut().pop_front() {
                Some((status, body)) => Ok(NetResponse {
                    status,
                    headers: HashMap::new(),
                    body,
                }),
                None => Err(Error::Net("connection failed".to_owned())),
            },
            // As the SDK reports a request the host couldn't make.
            Outcome::Fail => Err(Error::Net("connection failed".to_owned())),
        }
    }

    fn parse_epub_document(
        &self,
        _xhtml: &[u8],
        _book_id: &str,
        _spine_path: &str,
    ) -> Result<Vec<ito_rs::models::Page>> {
        panic!("HTML conversion is exercised in the real WASM/SwiftSoup smoke, not the native fake")
    }
}
