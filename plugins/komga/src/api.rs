//! Komga's REST API: one operation per endpoint the plugin uses.
//!
//! A [`Client`] is built per operation from the current settings (see [`Client::connect`]),
//! so it never holds on to a stale server URL or credential.

use std::collections::{HashMap, HashSet};

use ito_rs::net::NetResponse;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::dto::{
    ApiKeyDto, BookDto, CollectionDto, LibraryDto, PageDto, Paged, ReadListDto, SeriesDto,
    ServerInfoDto, UserDto, WebPubManifestDto,
};
use crate::error::{self, Result};
use crate::host::{Host, HttpRequest, Method};
use crate::settings::{Auth, Settings};

/// How many series or books a listing, a search page or a home section holds.
pub const PAGE_SIZE: i32 = 20;

/// A series' books are fetched in pages of this size until it is exhausted.
const BOOKS_PAGE_SIZE: i32 = 500;

/// The most pages a strict book listing follows before giving up, so a server that never says
/// it is done cannot keep the plugin asking.
const MAX_BOOK_PAGES: i32 = 100;

/// `Accept` for covers and pages: the formats iOS decodes, then anything else Komga serves as is.
pub const IMAGE_ACCEPT: &str = "image/jpeg,image/png,image/webp,image/*";

/// Series by title, then by when Komga first saw them, so series with the same title keep one
/// order from page to page. Komga ignores sort properties it does not know (`id` is one), so only
/// properties it honours are named.
const SORT_BY_TITLE: &str = "&sort=metadata.titleSort,asc&sort=created,asc";

/// Books in reading order, then by file path, which is unique, so books with the same number
/// keep one order from page to page.
const BOOKS_SORT: &str = "&sort=metadata.numberSort,asc&sort=url,asc";

/// Which series to list.
pub enum SeriesQuery<'a> {
    /// Every series the account can see, by title.
    All,
    /// One library's series, by title.
    Library(&'a str),
    /// Full-text search, best match first.
    Search(&'a str),
}

/// A job Komga queues for a whole library. Each needs an administrator account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryJob {
    /// Looks for new, changed and removed files.
    Scan,
    /// Re-reads every file, changed or not.
    DeepScan,
    /// Re-analyzes every book's media.
    Analyze,
    /// Re-reads every book's and series' metadata from its files.
    RefreshMetadata,
    /// Permanently removes the library's books and series that Komga moved to the trash.
    EmptyTrash,
}

impl LibraryJob {
    fn endpoint(self) -> &'static str {
        match self {
            LibraryJob::Scan => "scan",
            LibraryJob::DeepScan => "scan?deep=true",
            LibraryJob::Analyze => "analyze",
            LibraryJob::RefreshMetadata => "metadata/refresh",
            LibraryJob::EmptyTrash => "empty-trash",
        }
    }
}

/// A job Komga queues for one series or book. Each needs an administrator account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemJob {
    /// Re-analyzes the media.
    Analyze,
    /// Re-reads the metadata from the files.
    RefreshMetadata,
}

impl ItemJob {
    fn endpoint(self) -> &'static str {
        match self {
            ItemJob::Analyze => "analyze",
            ItemJob::RefreshMetadata => "metadata/refresh",
        }
    }
}

pub struct Client<'h, H: Host> {
    host: &'h H,
    base: String,
    auth: Auth,
}

impl<'h, H: Host> Client<'h, H> {
    /// A client for the server in the current settings, or the sentence that tells the user
    /// what to configure.
    pub fn connect(host: &'h H) -> Result<Self> {
        let Settings { server_url, auth } = Settings::load(host)?;
        Ok(Self {
            host,
            base: server_url,
            auth,
        })
    }

    /// The server URL, without a trailing slash.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// Headers that make an image request succeed. Ito's image loader sends exactly these in
    /// place of its default `User-Agent` and `Referer`.
    pub fn image_headers(&self) -> HashMap<String, String> {
        let (name, value) = self.auth.header();
        HashMap::from([
            (name.to_owned(), value),
            ("Accept".to_owned(), IMAGE_ACCEPT.to_owned()),
        ])
    }

    pub fn libraries(&self) -> Result<Vec<LibraryDto>> {
        self.get_json("/api/v1/libraries")
    }

    /// One page of series. `page` is 1-based, as Ito counts; Komga counts from 0.
    pub fn series_page(&self, query: SeriesQuery<'_>, page: i32) -> Result<Paged<SeriesDto>> {
        self.series_page_at(query, (page - 1).max(0), PAGE_SIZE)
    }

    /// `size` series from the 0-based page `page`.
    pub fn series_page_at(
        &self,
        query: SeriesQuery<'_>,
        page: i32,
        size: i32,
    ) -> Result<Paged<SeriesDto>> {
        let (sort, body) = match query {
            SeriesQuery::All => (SORT_BY_TITLE, json!({})),
            SeriesQuery::Library(id) => (
                SORT_BY_TITLE,
                json!({ "condition": { "libraryId": { "operator": "is", "value": id } } }),
            ),
            SeriesQuery::Search(text) => ("", json!({ "fullTextSearch": text })),
        };
        self.post_json(
            &format!("/api/v1/series/list?page={page}&size={size}{sort}"),
            &body,
        )
    }

    pub fn series(&self, id: &str) -> Result<SeriesDto> {
        validate_book_key(id)?;
        self.get_json(&format!("/api/v1/series/{id}"))
    }

    /// Every book of a series in reading order, whatever its state: callers decide which are
    /// readable.
    pub fn series_books(&self, series_id: &str) -> Result<Vec<BookDto>> {
        let body = json!({ "condition": { "seriesId": { "operator": "is", "value": series_id } } });
        let mut books = Vec::new();
        for page in 0.. {
            let batch: Paged<BookDto> = self.post_json(
                &format!("/api/v1/books/list?page={page}&size={BOOKS_PAGE_SIZE}{BOOKS_SORT}"),
                &body,
            )?;
            let has_next = batch.has_next() && !batch.content.is_empty();
            books.extend(batch.content);
            if !has_next {
                break;
            }
        }
        Ok(books)
    }

    /// Every book of a series, or an error: a sync snapshot that claims to be complete must be.
    /// A listing that says more is coming but sends nothing, repeats a book, or ends short of
    /// the total Komga reports is unreadable, not a smaller series.
    pub fn series_books_complete(&self, series_id: &str) -> Result<Vec<BookDto>> {
        validate_book_key(series_id)?;
        let body = json!({ "condition": { "seriesId": { "operator": "is", "value": series_id } } });
        let mut books: Vec<BookDto> = Vec::new();
        let mut seen = HashSet::new();
        for page in 0..MAX_BOOK_PAGES {
            let batch: Paged<BookDto> = self.post_json(
                &format!("/api/v1/books/list?page={page}&size={BOOKS_PAGE_SIZE}{BOOKS_SORT}"),
                &body,
            )?;
            let has_next = batch.has_next();
            if has_next && batch.content.is_empty() {
                return Err(error::unreadable_response());
            }
            for book in batch.content {
                if !seen.insert(book.id.clone()) {
                    return Err(error::unreadable_response());
                }
                books.push(book);
            }
            if !has_next {
                let total_matches = batch
                    .total_elements
                    .is_none_or(|total| usize::try_from(total).ok() == Some(books.len()));
                return if total_matches {
                    Ok(books)
                } else {
                    Err(error::unreadable_response())
                };
            }
        }
        Err(error::unreadable_response())
    }

    /// One book, with the signed-in user's progress.
    pub fn book(&self, book_id: &str) -> Result<BookDto> {
        validate_book_key(book_id)?;
        self.get_json(&format!("/api/v1/books/{book_id}"))
    }

    /// Sets the reading position to `page`, which Komga counts from 1. Reaching a book's last
    /// page completes it, as it does in Komga's own readers.
    pub fn set_page(&self, book_id: &str, page: i64) -> Result<()> {
        validate_book_key(book_id)?;
        let body =
            serde_json::to_vec(&json!({ "page": page })).map_err(error::unencodable_request)?;
        self.acknowledge(
            Method::Patch,
            format_args!("/api/v1/books/{book_id}/read-progress"),
            Some(body),
            204,
        )
    }

    /// Completes a book without sending a page number or changing any other user metadata. A 400
    /// is Komga declining this book (one it cannot read), which is not an error to retry.
    pub fn complete(&self, book_id: &str) -> Result<()> {
        validate_book_key(book_id)?;
        let response = self.execute_response(
            Method::Patch,
            format_args!("/api/v1/books/{book_id}/read-progress"),
            "application/json",
            Some(br#"{"completed":true}"#.to_vec()),
        )?;
        if response.status == 400 {
            return Err(ito_rs::Error::Unsupported.into());
        }
        error::check_acknowledged(response.status, 204, &self.auth)
    }

    /// Makes a book unread by deleting its progress. `{"completed":false}` is not an unread
    /// request: Komga rejects it and keeps the book completed.
    pub fn clear_progress(&self, book_id: &str) -> Result<()> {
        validate_book_key(book_id)?;
        self.acknowledge(
            Method::Delete,
            format_args!("/api/v1/books/{book_id}/read-progress"),
            None,
            204,
        )
    }

    /// One library, which also proves the id names one: Komga answers a queued job for some
    /// missing targets with the same 202 it gives a real one.
    pub fn library(&self, library_id: &str) -> Result<LibraryDto> {
        validate_book_key(library_id)?;
        self.get_json(&format!("/api/v1/libraries/{library_id}"))
    }

    /// Asks Komga to run a job on a library. The 202 only says the job was queued, not that it
    /// ran; every library job needs an administrator account.
    pub fn queue_library_job(&self, library_id: &str, job: LibraryJob) -> Result<()> {
        validate_book_key(library_id)?;
        self.queue(format_args!(
            "/api/v1/libraries/{library_id}/{}",
            job.endpoint()
        ))
    }

    /// Asks Komga to run a job on a series; queued, not finished, and administrators only.
    pub fn queue_series_job(&self, series_id: &str, job: ItemJob) -> Result<()> {
        validate_book_key(series_id)?;
        self.queue(format_args!(
            "/api/v1/series/{series_id}/{}",
            job.endpoint()
        ))
    }

    /// Asks Komga to run a job on a book; queued, not finished, and administrators only.
    pub fn queue_book_job(&self, book_id: &str, job: ItemJob) -> Result<()> {
        validate_book_key(book_id)?;
        self.queue(format_args!("/api/v1/books/{book_id}/{}", job.endpoint()))
    }

    fn queue(&self, path: impl std::fmt::Display) -> Result<()> {
        let response = self.execute_response(Method::Post, path, "application/json", None)?;
        error::check_admin_acknowledged(response.status, 202, &self.auth)
    }

    /// Drops every task waiting in Komga's queue, whoever queued it, and says how many there were
    /// when Komga reports it. Administrators only.
    pub fn clear_task_queue(&self) -> Result<Option<u64>> {
        let response =
            self.execute_response(Method::Delete, "/api/v1/tasks", "application/json", None)?;
        error::check_admin_acknowledged(response.status, 200, &self.auth)?;
        Ok(String::from_utf8_lossy(&response.body).trim().parse().ok())
    }

    /// Marks every book of a series read for the signed-in user. Komga answers 204 for a series
    /// that does not exist too, so callers read the series first.
    pub fn mark_series_read(&self, series_id: &str) -> Result<()> {
        validate_book_key(series_id)?;
        self.acknowledge(
            Method::Post,
            format_args!("/api/v1/series/{series_id}/read-progress"),
            None,
            204,
        )
    }

    /// Deletes the signed-in user's progress on every book of a series, page positions included.
    pub fn mark_series_unread(&self, series_id: &str) -> Result<()> {
        validate_book_key(series_id)?;
        self.acknowledge(
            Method::Delete,
            format_args!("/api/v1/series/{series_id}/read-progress"),
            None,
            204,
        )
    }

    /// The signed-in account, or `None` on a server that predates Komga's v2 account API.
    pub fn account(&self) -> Result<Option<UserDto>> {
        self.get_optional_json("/api/v2/users/me")
    }

    /// The account's API keys without their secret values, or `None` on a server without the
    /// v2 account API.
    pub fn api_keys(&self) -> Result<Option<Vec<ApiKeyDto>>> {
        self.get_optional_json("/api/v2/users/me/api-keys")
    }

    /// What `/actuator/info` reports about the server. Administrators only.
    pub fn server_info(&self) -> Result<ServerInfoDto> {
        let response =
            self.execute_response(Method::Get, "/actuator/info", "application/json", None)?;
        if response.status == 403 {
            return Err(error::admin_required());
        }
        error::check_status(response.status, &self.auth)?;
        parse(&response)
    }

    /// Every collection the account can see. A listing that is cut short or miscounted is
    /// unreadable: category sync must never treat part of the server as all of it.
    pub fn collections(&self) -> Result<Vec<CollectionDto>> {
        let page: Paged<CollectionDto> = self.get_json("/api/v1/collections?unpaged=true")?;
        let complete = !page.has_next()
            && page
                .total_elements
                .is_none_or(|total| usize::try_from(total).ok() == Some(page.content.len()));
        if complete {
            Ok(page.content)
        } else {
            Err(error::unreadable_response())
        }
    }

    /// One page of collections by name; `page` counts from 0.
    pub fn collections_page(&self, page: i32, size: i32) -> Result<Paged<CollectionDto>> {
        self.get_json(&format!(
            "/api/v1/collections?page={page}&size={size}&sort=name,asc"
        ))
    }

    pub fn collection(&self, collection_id: &str) -> Result<CollectionDto> {
        validate_book_key(collection_id)?;
        self.get_json(&format!("/api/v1/collections/{collection_id}"))
    }

    /// One page of a collection's visible series, in collection order.
    pub fn collection_series_page(
        &self,
        collection_id: &str,
        page: i32,
        size: i32,
    ) -> Result<Paged<SeriesDto>> {
        validate_book_key(collection_id)?;
        self.get_json(&format!(
            "/api/v1/collections/{collection_id}/series?page={page}&size={size}"
        ))
    }

    /// Replaces a collection's members with `series_ids`, in that order: Komga's PATCH is a
    /// replacement, not a merge, so anything left out is removed. Komga refuses an empty list
    /// (a collection cannot be emptied this way) and a duplicate. Needs an administrator account.
    pub fn set_collection_series(&self, collection_id: &str, series_ids: &[String]) -> Result<()> {
        validate_book_key(collection_id)?;
        for id in series_ids {
            validate_book_key(id)?;
        }
        let body = serde_json::to_vec(&json!({ "seriesIds": series_ids }))
            .map_err(error::unencodable_request)?;
        let response = self.execute_response(
            Method::Patch,
            format_args!("/api/v1/collections/{collection_id}"),
            "application/json",
            Some(body),
        )?;
        if response.status == 400 {
            return Err(error::refused(
                "collection.rejected",
                "Komga rejected the collection change (HTTP 400). Nothing was changed.",
            ));
        }
        error::check_admin_acknowledged(response.status, 204, &self.auth)
    }

    /// One page of read lists by name; `page` counts from 0.
    pub fn readlists_page(&self, page: i32, size: i32) -> Result<Paged<ReadListDto>> {
        self.get_json(&format!(
            "/api/v1/readlists?page={page}&size={size}&sort=name,asc"
        ))
    }

    pub fn readlist(&self, readlist_id: &str) -> Result<ReadListDto> {
        validate_book_key(readlist_id)?;
        self.get_json(&format!("/api/v1/readlists/{readlist_id}"))
    }

    /// One page of a read list's visible books, in read list order.
    pub fn readlist_books_page(
        &self,
        readlist_id: &str,
        page: i32,
        size: i32,
    ) -> Result<Paged<BookDto>> {
        validate_book_key(readlist_id)?;
        self.get_json(&format!(
            "/api/v1/readlists/{readlist_id}/books?page={page}&size={size}"
        ))
    }

    fn acknowledge(
        &self,
        method: Method,
        path: impl std::fmt::Display,
        body: Option<Vec<u8>>,
        expected: i32,
    ) -> Result<()> {
        let response = self.execute_response(method, path, "application/json", body)?;
        error::check_acknowledged(response.status, expected, &self.auth)
    }

    /// Books the user started and has not finished, most recently read first.
    pub fn in_progress_books(&self) -> Result<Paged<BookDto>> {
        let body =
            json!({ "condition": { "readStatus": { "operator": "is", "value": "IN_PROGRESS" } } });
        self.post_json(
            &format!("/api/v1/books/list?page=0&size={PAGE_SIZE}&sort=readProgress.readDate,desc"),
            &body,
        )
    }

    /// The next unread book of each series the user is partway through.
    pub fn on_deck_books(&self) -> Result<Paged<BookDto>> {
        self.get_json(&format!("/api/v1/books/ondeck?page=0&size={PAGE_SIZE}"))
    }

    pub fn new_series(&self) -> Result<Paged<SeriesDto>> {
        self.get_json(&format!("/api/v1/series/new?page=0&size={PAGE_SIZE}"))
    }

    pub fn updated_series(&self) -> Result<Paged<SeriesDto>> {
        self.get_json(&format!("/api/v1/series/updated?page=0&size={PAGE_SIZE}"))
    }

    /// The pages of a book, in order.
    pub fn book_pages(&self, book_id: &str) -> Result<Vec<PageDto>> {
        self.get_json(&format!("/api/v1/books/{book_id}/pages"))
    }

    /// The ordered text resources of an EPUB; manifest links are never followed as URLs.
    pub fn epub_manifest(&self, book_id: &str) -> Result<WebPubManifestDto> {
        validate_book_key(book_id)?;
        parse(&self.execute(
            Method::Get,
            format_args!("/api/v1/books/{book_id}/manifest/epub"),
            "application/webpub+json, application/json",
            None,
        )?)
    }

    /// Fetches a decoded EPUB-internal path from the configured server only.
    pub fn epub_resource(&self, book_id: &str, resource_path: &str) -> Result<Vec<u8>> {
        validate_book_key(book_id)?;
        let path = crate::epub::resource_api_path(book_id, resource_path)?;
        let response = self.execute(Method::Get, path, "application/xhtml+xml,text/html", None)?;
        Ok(response.body)
    }

    /// Fetches an image by its path relative to the server, e.g.
    /// `api/v1/series/{id}/thumbnail`. See [`image_path`] for what is accepted.
    pub fn image(&self, path: &str) -> Result<Vec<u8>> {
        let path = image_path(path)?;
        let response = self.execute(Method::Get, format_args!("/{path}"), IMAGE_ACCEPT, None)?;
        Ok(response.body)
    }

    /// Like [`Client::get_json`], but a 404 means the server doesn't offer the endpoint at all
    /// (a Komga that predates the v2 account API) and is `None`, not an error.
    fn get_optional_json<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        let response = self.execute_response(Method::Get, path, "application/json", None)?;
        if response.status == 404 {
            return Ok(None);
        }
        error::check_status(response.status, &self.auth)?;
        parse(&response).map(Some)
    }

    fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        parse(&self.execute(Method::Get, path, "application/json", None)?)
    }

    fn post_json<T: DeserializeOwned>(&self, path: &str, body: &Value) -> Result<T> {
        let body = serde_json::to_vec(body).map_err(error::unencodable_request)?;
        parse(&self.execute(Method::Post, path, "application/json", Some(body))?)
    }

    fn execute(
        &self,
        method: Method,
        path: impl std::fmt::Display,
        accept: &str,
        body: Option<Vec<u8>>,
    ) -> Result<NetResponse> {
        let response = self.execute_response(method, path, accept, body)?;
        error::check_status(response.status, &self.auth)?;
        Ok(response)
    }

    /// Sends a request without interpreting its status, for endpoint-specific status handling.
    fn execute_response(
        &self,
        method: Method,
        path: impl std::fmt::Display,
        accept: &str,
        body: Option<Vec<u8>>,
    ) -> Result<NetResponse> {
        let (auth_name, auth_value) = self.auth.header();
        let mut headers = vec![
            (auth_name.to_owned(), auth_value),
            ("Accept".to_owned(), accept.to_owned()),
        ];
        if body.is_some() {
            headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
        }
        let request = HttpRequest {
            method,
            url: format!("{}{path}", self.base),
            headers,
            body,
        };
        self.host.send(&request).map_err(|_| error::unreachable())
    }
}

/// Completes one book without sending a page number or changing any other user metadata.
/// Validate the opaque key as one URL-safe token before reading credentials or making a request.
pub fn complete_book(host: &impl Host, book_key: &str) -> Result<()> {
    validate_book_key(book_key)?;
    Client::connect(host)?.complete(book_key)
}

/// Checks an opaque book identifier before a caller loads or attaches credentials.
pub(crate) fn validate_book_key(book_key: &str) -> Result<()> {
    if book_key.is_empty()
        || matches!(book_key, "." | "..")
        || !book_key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~'))
    {
        return Err(error::invalid_book_key());
    }
    Ok(())
}

fn parse<T: DeserializeOwned>(response: &NetResponse) -> Result<T> {
    serde_json::from_slice(&response.body).map_err(|_| error::unreadable_response())
}

/// Checks the part of an `ito://com.atiinlabs.komga/...` image URL that follows the plugin id
/// before it is sent to the server together with the user's credentials.
///
/// Only Komga's own API is reachable: the path must start with `api/v1/`, so an absolute URL
/// (which would carry the credentials to another host) is refused, and a `..` segment, a
/// backslash, whitespace or a control character is refused too.
pub fn image_path(path: &str) -> Result<&str> {
    let allowed = path.starts_with("api/v1/")
        && !path
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        && !path.split(['/', '?', '#']).any(|segment| segment == "..");
    if allowed {
        Ok(path)
    } else {
        Err(error::invalid_image_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::NOT_CONFIGURED;
    use crate::testing::{BASE, FakeHost, fixtures, message};
    use ito_rs::Error;
    use ito_rs::error::ErrorCategory;

    fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
        request
            .headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn body_json(request: &HttpRequest) -> Value {
        serde_json::from_slice(request.body.as_deref().expect("request has a body")).unwrap()
    }

    #[test]
    fn epub_requests_preserve_base_prefix_auth_accept_and_resource_bytes() {
        let resource = [0xEF, 0xBB, 0xBF, b'<', 0xFF, 0, b'>'];
        let host = FakeHost::configured()
            .setting("server_url", "https://proxy.test/komga/")
            .respond(
                Method::Get,
                "https://proxy.test/komga/api/v1/books/B_1-2.~/manifest/epub",
                200,
                r#"{"readingOrder":[{"href":"https://untrusted.test/api/v1/books/B_1-2.~/resource/ch.xhtml"}],"metadata":{"title":"Ignored"}}"#,
            )
            .respond(
                Method::Get,
                "https://proxy.test/komga/api/v1/books/B_1-2.~/resource/OEBPS/Text/ch%201%23%3F.xhtml",
                200,
                resource,
            );
        let client = Client::connect(&host).unwrap();
        let manifest = client.epub_manifest("B_1-2.~").unwrap();
        assert_eq!(manifest.reading_order.len(), 1);
        assert_eq!(
            manifest.reading_order[0].href,
            "https://untrusted.test/api/v1/books/B_1-2.~/resource/ch.xhtml"
        );
        assert_eq!(
            client
                .epub_resource("B_1-2.~", "OEBPS/Text/ch 1#?.xhtml")
                .unwrap(),
            resource
        );
        let requests = host.requests();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            assert_eq!(request.method, Method::Get);
            assert_eq!(header(request, "X-API-Key"), Some("test-api-key"));
            assert_eq!(header(request, "Authorization"), None);
            assert_eq!(header(request, "Content-Type"), None);
            assert!(request.body.is_none());
        }
        assert_eq!(
            header(&requests[0], "Accept"),
            Some("application/webpub+json, application/json")
        );
        assert_eq!(
            header(&requests[1], "Accept"),
            Some("application/xhtml+xml,text/html")
        );
    }

    #[test]
    fn epub_endpoints_support_basic_auth_without_api_key_headers() {
        let host = FakeHost::new()
            .setting("server_url", BASE)
            .setting("username", "user")
            .setting("password", "pass")
            .json(
                Method::Get,
                "/api/v1/books/B1/manifest/epub",
                r#"{"readingOrder":[]}"#,
            )
            .json(Method::Get, "/api/v1/books/B1/resource/ch.xhtml", "<html/>");
        let client = Client::connect(&host).unwrap();
        client.epub_manifest("B1").unwrap();
        client.epub_resource("B1", "ch.xhtml").unwrap();
        for request in host.requests() {
            assert_eq!(
                header(&request, "Authorization"),
                Some("Basic dXNlcjpwYXNz")
            );
            assert_eq!(header(&request, "X-API-Key"), None);
        }
    }

    #[test]
    fn epub_endpoints_refuse_keys_and_paths_that_could_widen_the_request_target() {
        let host = FakeHost::configured();
        let client = Client::connect(&host).unwrap();
        for key in [
            "",
            ".",
            "..",
            "../B",
            "B/other",
            "B%2fother",
            "B?secret",
            "B#x",
            "https://untrusted.test/B",
            "//untrusted.test/B",
            "B\\other",
            "B\r\n",
        ] {
            assert!(client.epub_manifest(key).is_err());
            assert!(client.epub_resource(key, "ch.xhtml").is_err());
        }
        for path in [
            "",
            "../ch.xhtml",
            "OEBPS/../../ch.xhtml",
            "/ch.xhtml",
            "https://untrusted.test/ch.xhtml",
            "//untrusted.test/ch.xhtml",
            "OEBPS\\ch.xhtml",
            "OEBPS/./ch.xhtml",
            "OEBPS/\0.xhtml",
        ] {
            assert!(client.epub_resource("B1", path).is_err());
        }
        assert!(host.requests().is_empty());
    }

    #[test]
    fn malformed_epub_manifests_are_sanitized_instead_of_becoming_an_empty_spine() {
        for body in [
            r#"{"metadata":{"title":"private-content"}}"#,
            r#"{"readingOrder":null}"#,
            r#"{"readingOrder":[{"type":"application/xhtml+xml"}]}"#,
            "<html>private-content</html>",
        ] {
            let host =
                FakeHost::configured().json(Method::Get, "/api/v1/books/B1/manifest/epub", body);
            let error: Error = Client::connect(&host)
                .unwrap()
                .epub_manifest("B1")
                .unwrap_err()
                .into();
            assert!(matches!(error, Error::Host(_)));
            assert_eq!(
                message(error),
                "Komga sent a response Ito couldn't read. Check that the server URL points to Komga."
            );
        }
    }

    #[test]
    fn only_completion_maps_bad_request_to_unsupported() {
        let host = FakeHost::configured()
            .respond(
                Method::Patch,
                "https://komga.test/api/v1/books/B1/read-progress",
                400,
                "private-content",
            )
            .respond(
                Method::Get,
                "https://komga.test/api/v1/books/B1/manifest/epub",
                400,
                "private-content",
            )
            .respond(
                Method::Get,
                "https://komga.test/api/v1/books/B1/resource/ch.xhtml",
                400,
                "private-content",
            )
            .respond(
                Method::Get,
                "https://komga.test/api/v1/libraries",
                400,
                "private-content",
            );
        assert!(matches!(
            complete_book(&host, "B1"),
            Err(error::Failure::Other(Error::Unsupported))
        ));
        let client = Client::connect(&host).unwrap();
        for error in [
            client.epub_manifest("B1").unwrap_err(),
            client.epub_resource("B1", "ch.xhtml").unwrap_err(),
            client.libraries().unwrap_err(),
        ] {
            assert_eq!(
                message(error),
                "Komga returned an unexpected response (HTTP 400)."
            );
        }
    }

    #[test]
    fn completion_and_epub_requests_preserve_other_statuses_and_network_errors() {
        for status in [401, 403, 404, 500] {
            let host = FakeHost::configured()
                .respond(
                    Method::Patch,
                    "https://komga.test/api/v1/books/B1/read-progress",
                    status,
                    "private-content",
                )
                .respond(
                    Method::Get,
                    "https://komga.test/api/v1/books/B1/manifest/epub",
                    status,
                    "private-content",
                )
                .respond(
                    Method::Get,
                    "https://komga.test/api/v1/books/B1/resource/ch.xhtml",
                    status,
                    "private-content",
                );
            let client = Client::connect(&host).unwrap();
            let expected: Error = error::check_status(status, &Auth::ApiKey("test-api-key".into()))
                .unwrap_err()
                .into();
            let expected_category = expected.category();
            let expected_message = message(expected);
            for error in [
                complete_book(&host, "B1").unwrap_err(),
                client.epub_manifest("B1").unwrap_err(),
                client.epub_resource("B1", "ch.xhtml").unwrap_err(),
            ] {
                let actual: Error = error.into();
                assert_eq!(actual.category(), expected_category);
                assert_eq!(message(actual), expected_message);
            }
        }
        let host = FakeHost::configured()
            .fail(
                Method::Patch,
                "https://komga.test/api/v1/books/B1/read-progress",
            )
            .fail(
                Method::Get,
                "https://komga.test/api/v1/books/B1/manifest/epub",
            )
            .fail(
                Method::Get,
                "https://komga.test/api/v1/books/B1/resource/ch.xhtml",
            );
        let client = Client::connect(&host).unwrap();
        for error in [
            complete_book(&host, "B1").unwrap_err(),
            client.epub_manifest("B1").unwrap_err(),
            client.epub_resource("B1", "ch.xhtml").unwrap_err(),
        ] {
            let actual: Error = error.into();
            assert_eq!(actual.category(), ErrorCategory::Network);
            assert_eq!(
                message(actual),
                "Couldn't connect to Komga. Check the server URL and that the server is running."
            );
        }
    }

    #[test]
    fn completing_a_book_accepts_an_empty_204_and_never_sends_a_lower_page() {
        let host = FakeHost::configured()
            .setting("server_url", "https://proxy.test/komga/")
            .respond(
                Method::Patch,
                "https://proxy.test/komga/api/v1/books/B_1-2.~/read-progress",
                204,
                [],
            );
        crate::service::mark_chapter_read(&host, "B_1-2.~").unwrap();
        let requests = host.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, Method::Patch);
        assert_eq!(
            requests[0].url,
            "https://proxy.test/komga/api/v1/books/B_1-2.~/read-progress"
        );
        assert_eq!(body_json(&requests[0]), json!({ "completed": true }));
        assert_eq!(
            header(&requests[0], "Content-Type"),
            Some("application/json")
        );
    }

    #[test]
    fn completion_keys_cannot_widen_the_write_target_and_are_checked_before_credentials() {
        for key in [
            "",
            ".",
            "..",
            "../series/S",
            "B/../../series/S",
            "https://evil.test/B",
            "//evil.test/B",
            "B?key=private",
            "B#fragment",
            "B%2f..",
            "B;parameters",
            "B\\path",
            "B path",
            "B\r\nheader",
            "B\0",
        ] {
            let host = FakeHost::new();
            let error = crate::service::mark_chapter_read(&host, key).unwrap_err();
            assert!(matches!(error, Error::Host(_)));
            assert!(host.requests().is_empty());
        }
    }

    #[test]
    fn connecting_without_settings_asks_the_user_to_configure_the_plugin() {
        let host = FakeHost::new();
        assert_eq!(
            message(Client::connect(&host).err().unwrap()),
            NOT_CONFIGURED
        );
        assert!(
            host.requests().is_empty(),
            "nothing is sent without a server"
        );
    }

    #[test]
    fn every_request_carries_the_api_key_and_goes_to_the_configured_server() {
        let host =
            FakeHost::configured().json(Method::Get, "/api/v1/libraries", fixtures::LIBRARIES);
        let client = Client::connect(&host).unwrap();
        assert_eq!(client.base(), BASE);

        let libraries = client.libraries().unwrap();
        assert_eq!(libraries.len(), 1);
        assert_eq!(libraries[0].id, "0RZXGDDWFJZ22");
        assert_eq!(libraries[0].name, "Comics");

        let requests = host.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, Method::Get);
        assert_eq!(requests[0].url, "https://komga.test/api/v1/libraries");
        assert_eq!(header(&requests[0], "X-API-Key"), Some("test-api-key"));
        assert_eq!(header(&requests[0], "Authorization"), None);
        assert_eq!(header(&requests[0], "Accept"), Some("application/json"));
        assert!(requests[0].body.is_none());
    }

    #[test]
    fn username_and_password_are_sent_as_basic_auth_when_there_is_no_api_key() {
        let host = FakeHost::new()
            .setting("server_url", BASE)
            .setting("username", "user")
            .setting("password", "pass")
            .json(Method::Get, "/api/v1/libraries", fixtures::LIBRARIES);
        Client::connect(&host).unwrap().libraries().unwrap();

        let requests = host.requests();
        assert_eq!(
            header(&requests[0], "Authorization"),
            Some("Basic dXNlcjpwYXNz")
        );
        assert_eq!(header(&requests[0], "X-API-Key"), None);
    }

    #[test]
    fn the_api_key_wins_when_both_kinds_of_credentials_are_set() {
        let host = FakeHost::configured()
            .setting("username", "user")
            .setting("password", "pass")
            .json(Method::Get, "/api/v1/libraries", fixtures::LIBRARIES);
        Client::connect(&host).unwrap().libraries().unwrap();

        let requests = host.requests();
        assert_eq!(header(&requests[0], "X-API-Key"), Some("test-api-key"));
        assert_eq!(header(&requests[0], "Authorization"), None);
    }

    #[test]
    fn changed_settings_apply_to_the_next_client_without_a_restart() {
        let host =
            FakeHost::configured().json(Method::Get, "/api/v1/libraries", fixtures::LIBRARIES);
        Client::connect(&host).unwrap().libraries().unwrap();

        host.set_setting("server_url", "https://elsewhere.test/");
        host.set_setting("api_key", "another-key");
        host.add_response(
            Method::Get,
            "https://elsewhere.test/api/v1/libraries",
            200,
            fixtures::LIBRARIES,
        );
        Client::connect(&host).unwrap().libraries().unwrap();

        let requests = host.requests();
        assert_eq!(requests[1].url, "https://elsewhere.test/api/v1/libraries");
        assert_eq!(header(&requests[1], "X-API-Key"), Some("another-key"));
    }

    #[test]
    fn listing_all_series_is_sorted_by_title_and_has_no_condition() {
        let host = FakeHost::configured().json(
            Method::Post,
            "/api/v1/series/list?page=0&size=20&sort=metadata.titleSort,asc&sort=created,asc",
            fixtures::SERIES_LIST,
        );
        let page = Client::connect(&host)
            .unwrap()
            .series_page(SeriesQuery::All, 1)
            .unwrap();
        assert_eq!(page.content.len(), 5);
        assert!(!page.has_next());

        let requests = host.requests();
        assert_eq!(requests[0].method, Method::Post);
        assert_eq!(body_json(&requests[0]), json!({}));
        assert_eq!(
            header(&requests[0], "Content-Type"),
            Some("application/json")
        );
    }

    #[test]
    fn listing_a_library_filters_by_library_id() {
        let host = FakeHost::configured().json(
            Method::Post,
            "/api/v1/series/list?page=2&size=20&sort=metadata.titleSort,asc&sort=created,asc",
            fixtures::SERIES_LIST,
        );
        Client::connect(&host)
            .unwrap()
            .series_page(SeriesQuery::Library("LIB1"), 3)
            .unwrap();

        assert_eq!(
            body_json(&host.requests()[0]),
            json!({ "condition": { "libraryId": { "operator": "is", "value": "LIB1" } } })
        );
    }

    #[test]
    fn searching_posts_the_text_and_keeps_komgas_relevance_order() {
        let host = FakeHost::configured().json(
            Method::Post,
            "/api/v1/series/list?page=0&size=20",
            fixtures::SERIES_SEARCH_HARBOR,
        );
        let page = Client::connect(&host)
            .unwrap()
            .series_page(SeriesQuery::Search("night harbor"), 1)
            .unwrap();
        assert_eq!(page.content.len(), 1);

        let requests = host.requests();
        // No `sort` parameter: Komga then orders full-text results by relevance.
        assert_eq!(
            requests[0].url,
            "https://komga.test/api/v1/series/list?page=0&size=20"
        );
        assert_eq!(
            body_json(&requests[0]),
            json!({ "fullTextSearch": "night harbor" })
        );
    }

    #[test]
    fn ito_pages_are_one_based_and_komga_pages_are_zero_based() {
        for (ito_page, komga_page) in [(1, 0), (2, 1), (10, 9), (0, 0), (-3, 0)] {
            let host = FakeHost::configured().json(
                Method::Post,
                &format!("/api/v1/series/list?page={komga_page}&size=20"),
                fixtures::SERIES_SEARCH_HARBOR,
            );
            Client::connect(&host)
                .unwrap()
                .series_page(SeriesQuery::Search("x"), ito_page)
                .unwrap();
        }
    }

    #[test]
    fn a_page_that_is_not_last_reports_a_next_page() {
        let host = FakeHost::configured().json(
            Method::Post,
            "/api/v1/series/list?page=0&size=20&sort=metadata.titleSort,asc&sort=created,asc",
            fixtures::SERIES_LIST_FIRST_PAGE,
        );
        let page = Client::connect(&host)
            .unwrap()
            .series_page(SeriesQuery::All, 1)
            .unwrap();
        assert_eq!(page.content.len(), 2);
        assert!(page.has_next());
    }

    #[test]
    fn a_series_is_fetched_by_id() {
        let host = FakeHost::configured().json(
            Method::Get,
            "/api/v1/series/0RZXGDDYZJRQS",
            fixtures::SERIES_NIGHT_HARBOR,
        );
        let series = Client::connect(&host)
            .unwrap()
            .series("0RZXGDDYZJRQS")
            .unwrap();
        assert_eq!(series.id, "0RZXGDDYZJRQS");
        assert_eq!(series.metadata.title, "Night Harbor");
    }

    #[test]
    fn a_series_books_come_back_in_reading_order_from_one_request() {
        let host = FakeHost::configured().json(
            Method::Post,
            "/api/v1/books/list?page=0&size=500&sort=metadata.numberSort,asc&sort=url,asc",
            fixtures::BOOKS_NIGHT_HARBOR,
        );
        let books = Client::connect(&host)
            .unwrap()
            .series_books("0RZXGDDYZJRQS")
            .unwrap();
        assert_eq!(books.len(), 6);
        assert_eq!(books[0].name, "Night Harbor v01");
        assert_eq!(host.requests().len(), 1);
        assert_eq!(
            body_json(&host.requests()[0]),
            json!({ "condition": { "seriesId": { "operator": "is", "value": "0RZXGDDYZJRQS" } } })
        );
    }

    /// Splits a captured books page into two pages the way a long series would arrive.
    fn two_pages_of_books() -> (String, String) {
        let mut first: Value = serde_json::from_str(fixtures::BOOKS_NIGHT_HARBOR).unwrap();
        let mut second = first.clone();
        let all = first["content"].as_array().unwrap().clone();
        first["content"] = Value::Array(all[..4].to_vec());
        first["last"] = Value::Bool(false);
        second["content"] = Value::Array(all[4..].to_vec());
        second["last"] = Value::Bool(true);
        (first.to_string(), second.to_string())
    }

    #[test]
    fn a_long_series_is_fetched_page_by_page_until_the_last() {
        let (first, second) = two_pages_of_books();
        let host = FakeHost::configured()
            .respond(
                Method::Post,
                "https://komga.test/api/v1/books/list?page=0&size=500&sort=metadata.numberSort,asc&sort=url,asc",
                200,
                &first,
            )
            .respond(
                Method::Post,
                "https://komga.test/api/v1/books/list?page=1&size=500&sort=metadata.numberSort,asc&sort=url,asc",
                200,
                &second,
            );
        let books = Client::connect(&host).unwrap().series_books("S").unwrap();
        let names: Vec<&str> = books.iter().map(|book| book.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Night Harbor v01",
                "Night Harbor v02",
                "Night Harbor v03",
                "Night Harbor v04",
                "Night Harbor v05",
                "Night Harbor v06"
            ]
        );
        assert_eq!(host.requests().len(), 2);
    }

    #[test]
    fn paging_stops_when_a_server_claims_more_pages_but_sends_none() {
        let host = FakeHost::configured().respond(
            Method::Post,
            "https://komga.test/api/v1/books/list?page=0&size=500&sort=metadata.numberSort,asc&sort=url,asc",
            200,
            r#"{"content":[],"last":false}"#,
        );
        let books = Client::connect(&host).unwrap().series_books("S").unwrap();
        assert!(books.is_empty());
        assert_eq!(host.requests().len(), 1);
    }

    #[test]
    fn keep_reading_asks_for_in_progress_books_by_read_date() {
        let host = FakeHost::configured().json(
            Method::Post,
            "/api/v1/books/list?page=0&size=20&sort=readProgress.readDate,desc",
            fixtures::BOOKS_IN_PROGRESS,
        );
        let page = Client::connect(&host).unwrap().in_progress_books().unwrap();
        assert_eq!(page.content.len(), 3);
        assert_eq!(
            body_json(&host.requests()[0]),
            json!({ "condition": { "readStatus": { "operator": "is", "value": "IN_PROGRESS" } } })
        );
    }

    #[test]
    fn the_home_feeds_use_komgas_own_endpoints() {
        let host = FakeHost::configured()
            .json(
                Method::Get,
                "/api/v1/books/ondeck?page=0&size=20",
                fixtures::BOOKS_ONDECK,
            )
            .json(
                Method::Get,
                "/api/v1/series/new?page=0&size=20",
                fixtures::SERIES_NEW,
            )
            .json(
                Method::Get,
                "/api/v1/series/updated?page=0&size=20",
                fixtures::SERIES_UPDATED,
            );
        let client = Client::connect(&host).unwrap();
        assert_eq!(client.on_deck_books().unwrap().content.len(), 1);
        assert_eq!(client.new_series().unwrap().content.len(), 5);
        assert_eq!(client.updated_series().unwrap().content.len(), 3);
    }

    #[test]
    fn a_books_pages_are_listed_by_number() {
        let host = FakeHost::configured().json(
            Method::Get,
            "/api/v1/books/B1/pages",
            fixtures::PAGES_NIGHT_HARBOR_V01,
        );
        let pages = Client::connect(&host).unwrap().book_pages("B1").unwrap();
        let numbers: Vec<i32> = pages.iter().map(|page| page.number).collect();
        assert_eq!(numbers, (1..=12).collect::<Vec<_>>());
    }

    #[test]
    fn an_image_is_fetched_with_credentials_from_the_configured_server() {
        let host = FakeHost::configured().respond(
            Method::Get,
            "https://komga.test/api/v1/series/S1/thumbnail",
            200,
            vec![0xFF, 0xD8, 0xFF, 0xE0],
        );
        let bytes = Client::connect(&host)
            .unwrap()
            .image("api/v1/series/S1/thumbnail")
            .unwrap();
        assert_eq!(bytes, [0xFF, 0xD8, 0xFF, 0xE0]);

        let requests = host.requests();
        assert_eq!(requests[0].method, Method::Get);
        assert_eq!(header(&requests[0], "X-API-Key"), Some("test-api-key"));
        assert_eq!(header(&requests[0], "Accept"), Some(IMAGE_ACCEPT));
    }

    #[test]
    fn an_image_path_keeps_its_query_string() {
        let host = FakeHost::configured().respond(
            Method::Get,
            "https://komga.test/api/v1/books/B1/pages/3?convert=jpeg",
            200,
            vec![1, 2, 3],
        );
        let bytes = Client::connect(&host)
            .unwrap()
            .image("api/v1/books/B1/pages/3?convert=jpeg")
            .unwrap();
        assert_eq!(bytes, [1, 2, 3]);
    }

    #[test]
    fn only_komgas_api_paths_are_accepted_for_images() {
        for good in [
            "api/v1/series/S1/thumbnail",
            "api/v1/books/B1/pages/3?convert=jpeg",
            "api/v1/books/B1/thumbnail",
        ] {
            assert_eq!(image_path(good).unwrap(), good);
        }
    }

    #[test]
    fn absolute_urls_and_other_paths_are_never_fetched_with_credentials() {
        let host = FakeHost::configured();
        let client = Client::connect(&host).unwrap();
        for bad in [
            "https://evil.example/api/v1/series/S1/thumbnail",
            "http://evil.example/x.jpg",
            "//evil.example/api/v1/x",
            "/api/v1/series/S1/thumbnail",
            "api/v2/series/S1/thumbnail",
            "API/V1/series/S1/thumbnail",
            "api/v1",
            "api/v1x/series",
            "series/S1/thumbnail",
            "komga/api/v1/series/S1/thumbnail",
            "",
            "api/v1/../../etc/passwd",
            "api/v1/series/../../../admin",
            "api/v1/series/S1/thumbnail?next=../../x",
            "api/v1/series\\S1",
            "api/v1/series/S1 /thumbnail",
            "api/v1/series/S1\n/thumbnail",
            "api/v1/series/S1\u{0}/thumbnail",
        ] {
            let err = client.image(bad).unwrap_err();
            assert_eq!(
                message(err),
                "Komga images must be requested with a path that starts with api/v1/.",
                "{bad:?}"
            );
        }
        assert!(host.requests().is_empty(), "a refused path sends nothing");
    }

    #[test]
    fn an_image_error_status_is_an_error() {
        let host = FakeHost::configured().respond(
            Method::Get,
            "https://komga.test/api/v1/series/S1/thumbnail",
            404,
            "not here",
        );
        let err = Client::connect(&host)
            .unwrap()
            .image("api/v1/series/S1/thumbnail")
            .unwrap_err();
        assert!(message(err).contains("HTTP 404"));
    }

    #[test]
    fn a_rejected_api_key_is_reported_with_its_status() {
        let host = FakeHost::configured().respond(
            Method::Get,
            "https://komga.test/api/v1/libraries",
            401,
            r#"{"status":401,"error":"Unauthorized"}"#,
        );
        let error: Error = Client::connect(&host)
            .unwrap()
            .libraries()
            .unwrap_err()
            .into();
        assert_eq!(error.category(), ErrorCategory::Unauthorized);
        assert_eq!(message(error), "Komga rejected the API key (HTTP 401).");
    }

    #[test]
    fn a_rejected_login_is_reported_as_such() {
        let host = FakeHost::new()
            .setting("server_url", BASE)
            .setting("username", "user")
            .setting("password", "wrong")
            .respond(Method::Get, "https://komga.test/api/v1/libraries", 401, "");
        let err = Client::connect(&host).unwrap().libraries().unwrap_err();
        assert_eq!(
            message(err),
            "Komga rejected the username or password (HTTP 401)."
        );
    }

    #[test]
    fn a_failed_connection_is_reported_without_internals() {
        let host = FakeHost::configured().fail(Method::Get, "https://komga.test/api/v1/libraries");
        let error: Error = Client::connect(&host)
            .unwrap()
            .libraries()
            .unwrap_err()
            .into();
        assert_eq!(error.category(), ErrorCategory::Network);
        assert_eq!(
            message(error),
            "Couldn't connect to Komga. Check the server URL and that the server is running."
        );
    }

    #[test]
    fn a_server_error_never_echoes_the_response_body() {
        let host = FakeHost::configured().respond(
            Method::Get,
            "https://komga.test/api/v1/libraries",
            500,
            "FFI Error in net_fetch_v2: secret-token-in-url",
        );
        let error: Error = Client::connect(&host)
            .unwrap()
            .libraries()
            .unwrap_err()
            .into();
        assert_eq!(error.category(), ErrorCategory::Server);
        let text = message(error);
        assert!(text.contains("HTTP 500"));
        assert!(!text.contains("secret"), "{text}");
    }

    #[test]
    fn a_page_that_is_not_komga_json_is_reported_as_unreadable() {
        let host = FakeHost::configured().respond(
            Method::Get,
            "https://komga.test/api/v1/libraries",
            200,
            "<html><body>Sign in</body></html>",
        );
        let err = Client::connect(&host).unwrap().libraries().unwrap_err();
        assert_eq!(
            message(err),
            "Komga sent a response Ito couldn't read. Check that the server URL points to Komga."
        );
    }
}
