//! Sync, against responses captured from a disposable Komga.
//!
//! The captured server held three synthetic series. Page numbers there are Komga's 1-based ones;
//! Ito's are 0-based, which is what the sync requests below carry.

use ito_rs::Error;
use ito_rs::error::ErrorCategory;
use ito_rs::sync::{
    ChapterRef, EntryRef, ErrorCategoryWire, EventOutcome, MediaKindWire, PullScope, ReadOrigin,
    SyncEvent, SyncEventEnvelope, SyncEventResult, SyncPullRequest, SyncPullResponse,
    SyncPushRequest, SyncTopic,
};
use ito_rs::wire::Envelope;
use serde_json::{Value, json};

use crate::error::Failure;
use crate::host::{HttpRequest, Method};
use crate::sync;
use crate::testing::{BASE, FakeHost, fixtures};

const SERIES: &str = "0SEZQMZQY1X1N";
const BETA: &str = "0SEZQMZR21QP5";
const IN_PROGRESS: &str = "0SEZQMZQY1X1P";
const COMPLETED: &str = "0SEZQMZQY1X1Q";
const UNREAD: &str = "0SEZQMZR21QP4";

fn book_url(id: &str) -> String {
    format!("{BASE}/api/v1/books/{id}")
}

fn progress_url(id: &str) -> String {
    format!("{BASE}/api/v1/books/{id}/read-progress")
}

const BOOKS_URL: &str = "https://komga.test/api/v1/books/list?page=0&size=500&sort=metadata.numberSort,asc&sort=url,asc";

/// A server holding the three captured Alpha books.
fn server() -> FakeHost {
    FakeHost::configured()
        .respond(
            Method::Get,
            &book_url(IN_PROGRESS),
            200,
            fixtures::PLATFORM_BOOK_IN_PROGRESS,
        )
        .respond(
            Method::Get,
            &book_url(COMPLETED),
            200,
            fixtures::PLATFORM_BOOK_COMPLETED,
        )
        .respond(
            Method::Get,
            &book_url(UNREAD),
            200,
            fixtures::PLATFORM_BOOK_UNREAD,
        )
}

fn entry(key: &str) -> EntryRef {
    EntryRef {
        kind: MediaKindWire::Manga,
        key: key.into(),
    }
}

fn chapter(key: &str) -> ChapterRef {
    ChapterRef {
        key: key.into(),
        number: None,
    }
}

fn page(key: &str, page: u32, count: Option<u32>) -> SyncEvent {
    SyncEvent::PageProgress {
        chapter: chapter(key),
        page,
        page_count: count,
        at_ms: 1,
    }
}

fn read(key: &str, read: bool, origin: ReadOrigin) -> SyncEvent {
    SyncEvent::ChapterRead {
        chapter: chapter(key),
        read,
        at_ms: 1,
        origin,
    }
}

fn push_request(events: Vec<SyncEvent>) -> SyncPushRequest {
    SyncPushRequest {
        v: 1,
        now_ms: 1,
        entry: entry(SERIES),
        events: events
            .into_iter()
            .enumerate()
            .map(|(id, event)| SyncEventEnvelope {
                id: id as u64 + 1,
                event,
            })
            .collect(),
    }
}

fn push(host: &FakeHost, events: Vec<SyncEvent>) -> Vec<SyncEventResult> {
    let response = sync::push(host, &push_request(events)).unwrap();
    response.validate().expect("the SDK accepts the response");
    response.results
}

fn only(mut results: Vec<SyncEventResult>) -> SyncEventResult {
    assert_eq!(results.len(), 1);
    results.remove(0)
}

fn writes(host: &FakeHost) -> Vec<HttpRequest> {
    host.requests()
        .into_iter()
        .filter(|request| request.method != Method::Get)
        .collect()
}

fn body(request: &HttpRequest) -> Value {
    serde_json::from_slice(request.body.as_deref().expect("a body")).unwrap()
}

fn outcome(result: &SyncEventResult) -> &EventOutcome {
    &result.outcome
}

// ---- push ---------------------------------------------------------------------------------

#[test]
fn the_plugin_declares_the_topics_komga_can_hold() {
    let info = sync::info();
    info.validate().unwrap();
    // No library membership or bookmarks: Komga has neither. Collections are the categories.
    assert_eq!(
        info.push_topics,
        [
            SyncTopic::Categories,
            SyncTopic::ReadState,
            SyncTopic::PageProgress
        ]
    );
    assert_eq!(info.pull_topics, info.push_topics);
    assert_eq!(info.pull_scopes, [PullScope::Entry, PullScope::Library]);
    assert_eq!(info.kinds, [MediaKindWire::Manga]);
    assert_eq!(info.categories, ito_rs::sync::CategoryModel::Remote);
}

#[test]
fn ito_page_indexes_are_sent_as_komgas_one_based_pages() {
    let host = server().respond(Method::Patch, &progress_url(UNREAD), 204, []);
    // Page index 0 is the first page: a reader who only opened the book has a position.
    let result = only(push(&host, vec![page(UNREAD, 0, Some(5))]));
    assert_eq!(result.outcome, EventOutcome::Ok);
    let sent = writes(&host);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, Method::Patch);
    assert_eq!(sent[0].url, progress_url(UNREAD));
    assert_eq!(body(&sent[0]), json!({ "page": 1 }));
    assert_eq!(
        sent[0]
            .headers
            .iter()
            .find(|(name, _)| name == "X-API-Key")
            .map(|(_, v)| v.as_str()),
        Some("test-api-key")
    );

    let host = server().respond(Method::Patch, &progress_url(IN_PROGRESS), 204, []);
    // Page index 3 of five pages is the fourth page.
    assert_eq!(
        only(push(&host, vec![page(IN_PROGRESS, 3, None)])).outcome,
        EventOutcome::Ok
    );
    assert_eq!(body(&writes(&host)[0]), json!({ "page": 4 }));
}

#[test]
fn automatic_progress_never_lowers_a_page_or_writes_to_a_read_book() {
    let host = server();
    // The server is on page 2: index 0 (page 1) is behind it and index 1 (page 2) is level.
    for index in [0, 1] {
        let result = only(push(&host, vec![page(IN_PROGRESS, index, Some(5))]));
        assert_eq!(
            result.outcome,
            EventOutcome::AlreadyApplied,
            "index {index}"
        );
    }
    // A read book stays read, whatever page Ito reports.
    let result = only(push(&host, vec![page(COMPLETED, 0, Some(5))]));
    assert_eq!(result.outcome, EventOutcome::AlreadyApplied);
    assert!(writes(&host).is_empty());
}

#[test]
fn a_position_komga_cannot_hold_is_refused_before_any_write() {
    let host = server();
    let out_of_range = push(
        &host,
        vec![page(IN_PROGRESS, 5, Some(5)), page(UNREAD, 0, Some(5))],
    );
    assert_eq!(out_of_range[0].outcome, EventOutcome::Error);
    assert_eq!(out_of_range[0].category, Some(ErrorCategoryWire::Other));
    assert_eq!(out_of_range[0].code.as_deref(), Some("page.out_of_range"));
    // Nothing after a failure runs: its order may matter.
    assert_eq!(out_of_range[1].outcome, EventOutcome::Error);
    assert_eq!(
        out_of_range[1].code.as_deref(),
        Some("previous.not_applied")
    );

    let mismatch = only(push(&host, vec![page(UNREAD, 0, Some(9))]));
    assert_eq!(mismatch.code.as_deref(), Some("page_count.mismatch"));
    assert!(writes(&host).is_empty());
}

#[test]
fn the_last_page_is_sent_like_any_other_and_a_text_epub_is_not_paged_at_all() {
    let host = server().respond(Method::Patch, &progress_url(UNREAD), 204, []);
    assert_eq!(
        only(push(&host, vec![page(UNREAD, 4, Some(5))])).outcome,
        EventOutcome::Ok
    );
    assert_eq!(body(&writes(&host)[0]), json!({ "page": 5 }));

    // A reflowable EPUB is paged by Ito's own conversion, which Komga's pages do not match.
    let mut epub: Value = serde_json::from_str(fixtures::PLATFORM_BOOK_UNREAD).unwrap();
    epub["media"]["mediaProfile"] = json!("EPUB");
    epub["media"]["epubDivinaCompatible"] = json!(false);
    let host =
        FakeHost::configured().respond(Method::Get, &book_url(UNREAD), 200, epub.to_string());
    assert_eq!(
        only(push(&host, vec![page(UNREAD, 1, None)])).outcome,
        EventOutcome::Unsupported
    );
    assert!(writes(&host).is_empty());
}

#[test]
fn reading_a_chapter_completes_it_once_and_only_on_a_204() {
    let host = server().respond(Method::Patch, &progress_url(UNREAD), 204, []);
    assert_eq!(
        only(push(&host, vec![read(UNREAD, true, ReadOrigin::Manual)])).outcome,
        EventOutcome::Ok
    );
    assert_eq!(body(&writes(&host)[0]), json!({ "completed": true }));

    let host = server();
    let result = only(push(
        &host,
        vec![read(COMPLETED, true, ReadOrigin::MarkPrevious)],
    ));
    assert_eq!(result.outcome, EventOutcome::AlreadyApplied);
    assert!(writes(&host).is_empty());

    // A gateway that answers 200 with a page of its own did not apply anything.
    let host = server().respond(
        Method::Patch,
        &progress_url(UNREAD),
        200,
        "<html>sign in</html>",
    );
    let result = only(push(&host, vec![read(UNREAD, true, ReadOrigin::Manual)]));
    assert_eq!(result.outcome, EventOutcome::Error);
    assert_eq!(result.code.as_deref(), Some("remote.not_acknowledged"));
}

#[test]
fn unread_deletes_the_progress_and_only_when_the_user_asked_for_it() {
    let host = server().respond(Method::Delete, &progress_url(COMPLETED), 204, []);
    assert_eq!(
        only(push(
            &host,
            vec![read(COMPLETED, false, ReadOrigin::Manual)]
        ))
        .outcome,
        EventOutcome::Ok
    );
    let writes_made = writes(&host);
    assert_eq!(writes_made.len(), 1);
    assert_eq!(writes_made[0].method, Method::Delete);
    // Komga rejects `{"completed":false}`, so unread never sends a body.
    assert!(writes_made[0].body.is_none());

    // Nothing to delete is already unread.
    let host = server();
    assert_eq!(
        only(push(&host, vec![read(UNREAD, false, ReadOrigin::Manual)])).outcome,
        EventOutcome::AlreadyApplied
    );
    // An unread that is not the user's own is not something to write.
    assert_eq!(
        only(push(
            &host,
            vec![read(COMPLETED, false, ReadOrigin::MarkPrevious)]
        ))
        .outcome,
        EventOutcome::Unsupported
    );
    assert!(writes(&host).is_empty());
}

#[test]
fn a_chapter_outside_the_entry_is_never_written() {
    let mut elsewhere: Value = serde_json::from_str(fixtures::PLATFORM_BOOK_UNREAD).unwrap();
    elsewhere["seriesId"] = json!("SOMEONE_ELSES");
    let host =
        FakeHost::configured().respond(Method::Get, &book_url(UNREAD), 200, elsewhere.to_string());
    let result = only(push(&host, vec![read(UNREAD, true, ReadOrigin::Manual)]));
    assert_eq!(result.outcome, EventOutcome::Error);
    assert_eq!(result.category, Some(ErrorCategoryWire::Other));
    assert_eq!(result.code.as_deref(), Some("chapter.not_in_entry"));
    assert!(writes(&host).is_empty());
}

#[test]
fn failures_carry_the_category_ito_acts_on_and_never_server_content() {
    for (status, category, code) in [
        (401, ErrorCategoryWire::Unauthorized, "remote.rejected"),
        (403, ErrorCategoryWire::Unauthorized, "remote.rejected"),
        (404, ErrorCategoryWire::NotFound, "remote.not_found"),
        (503, ErrorCategoryWire::Server, "remote.server_error"),
    ] {
        let host = FakeHost::configured().respond(
            Method::Get,
            &book_url(UNREAD),
            status,
            "private-content",
        );
        let result = only(push(&host, vec![read(UNREAD, true, ReadOrigin::Manual)]));
        assert_eq!(result.category, Some(category), "{status}");
        assert_eq!(result.code.as_deref(), Some(code), "{status}");
    }
    let host = FakeHost::configured().fail(Method::Get, &book_url(UNREAD));
    let result = only(push(&host, vec![read(UNREAD, true, ReadOrigin::Manual)]));
    assert_eq!(result.category, Some(ErrorCategoryWire::Network));
    assert_eq!(result.code.as_deref(), Some("remote.unreachable"));

    // A write that fails is reported too, and the replay re-reads before it writes.
    let host = server().respond(Method::Patch, &progress_url(UNREAD), 500, "private-content");
    let result = only(push(&host, vec![read(UNREAD, true, ReadOrigin::Manual)]));
    assert_eq!(result.category, Some(ErrorCategoryWire::Server));
}

#[test]
fn events_komga_has_no_equivalent_for_are_unsupported_without_a_request() {
    let host = FakeHost::configured();
    let results = push(
        &host,
        vec![
            SyncEvent::LibraryAdded { at_ms: 1 },
            SyncEvent::LibraryRemoved { at_ms: 1 },
            SyncEvent::Bookmark {
                chapter: chapter(UNREAD),
                bookmarked: true,
                at_ms: 1,
            },
            SyncEvent::Unknown,
        ],
    );
    assert!(
        results
            .iter()
            .all(|result| *outcome(result) == EventOutcome::Unsupported)
    );
    assert!(host.requests().is_empty());
}

#[test]
fn a_batch_runs_in_order_and_stops_at_the_first_failure() {
    let host = server()
        .respond(Method::Patch, &progress_url(UNREAD), 204, [])
        .respond(Method::Delete, &progress_url(UNREAD), 204, []);
    let results = push(
        &host,
        vec![
            read(UNREAD, true, ReadOrigin::Manual),
            read(UNREAD, false, ReadOrigin::Manual),
        ],
    );
    // The fake does not remember writes, so the second read still sees an unread book.
    assert_eq!(results[0].outcome, EventOutcome::Ok);
    assert_eq!(results[1].outcome, EventOutcome::AlreadyApplied);

    let host = FakeHost::configured()
        .respond(Method::Get, &book_url(UNREAD), 500, [])
        .respond(
            Method::Get,
            &book_url(IN_PROGRESS),
            200,
            fixtures::PLATFORM_BOOK_IN_PROGRESS,
        );
    let results = push(
        &host,
        vec![
            read(UNREAD, true, ReadOrigin::Manual),
            page(IN_PROGRESS, 3, None),
        ],
    );
    assert_eq!(results[0].outcome, EventOutcome::Error);
    assert_eq!(results[1].code.as_deref(), Some("previous.not_applied"));
    assert_eq!(host.requests().len(), 1);
}

#[test]
fn events_after_a_failure_carry_its_category_so_the_host_retries_or_pauses_as_it_would_for_it() {
    for (status, category) in [
        (503, ErrorCategoryWire::Server),
        (401, ErrorCategoryWire::Unauthorized),
        (404, ErrorCategoryWire::NotFound),
    ] {
        let host = server().respond(Method::Get, &book_url(UNREAD), status, "private-content");
        let results = push(
            &host,
            vec![
                read(UNREAD, true, ReadOrigin::Manual),
                page(IN_PROGRESS, 3, None),
                read(COMPLETED, false, ReadOrigin::Manual),
            ],
        );
        assert_eq!(results.len(), 3, "{status}");
        for skipped in &results[1..] {
            assert_eq!(skipped.outcome, EventOutcome::Error, "{status}");
            assert_eq!(skipped.category, Some(category.clone()), "{status}");
            assert_eq!(skipped.code.as_deref(), Some("previous.not_applied"));
        }
        assert_eq!(host.requests().len(), 1, "{status}");
    }

    // A server that cannot be reached is retryable, and so is everything it blocked.
    let host = server().fail(Method::Get, &book_url(UNREAD));
    let results = push(
        &host,
        vec![
            read(UNREAD, true, ReadOrigin::Manual),
            page(IN_PROGRESS, 3, None),
        ],
    );
    assert_eq!(results[0].category, Some(ErrorCategoryWire::Network));
    assert_eq!(results[1].category, Some(ErrorCategoryWire::Network));
    assert_eq!(results[1].code.as_deref(), Some("previous.not_applied"));
}

#[test]
fn keys_that_could_widen_the_target_are_refused_before_any_request() {
    for key in ["../series", "a/b", "a?x=1", "", "a b"] {
        let host = server();
        let result = only(push(&host, vec![read(key, true, ReadOrigin::Manual)]));
        assert_eq!(result.code.as_deref(), Some("key.invalid"), "{key:?}");
        assert!(host.requests().is_empty(), "{key:?}");
    }
}

#[test]
fn malformed_pushes_and_an_unconfigured_plugin_fail_the_whole_call() {
    let host = FakeHost::configured();
    let mut request = push_request(vec![read(UNREAD, true, ReadOrigin::Manual)]);
    request.v = 2;
    assert!(sync::push(&host, &request).is_err());
    let mut request = push_request(vec![read(UNREAD, true, ReadOrigin::Manual)]);
    request.entry.kind = MediaKindWire::Anime;
    assert!(sync::push(&host, &request).is_err());
    let many: Vec<SyncEvent> = (0..21)
        .map(|_| read(UNREAD, true, ReadOrigin::Manual))
        .collect();
    assert!(sync::push(&host, &push_request(many)).is_err());
    assert!(host.requests().is_empty());

    let host = FakeHost::new();
    let error = Error::from(
        sync::push(
            &host,
            &push_request(vec![read(UNREAD, true, ReadOrigin::Manual)]),
        )
        .unwrap_err(),
    );
    assert_eq!(error.category(), ErrorCategory::NeedsSetup);
    assert!(host.requests().is_empty());
}

// ---- pull ---------------------------------------------------------------------------------

fn series_json(index: usize) -> Value {
    let list: Value = serde_json::from_str(fixtures::PLATFORM_SERIES_LIST).unwrap();
    list["content"][index].clone()
}

fn pull_request(
    scope: PullScope,
    entry_key: Option<&str>,
    cursor: Option<&str>,
) -> SyncPullRequest {
    SyncPullRequest {
        v: 1,
        now_ms: 1,
        scope,
        entry: entry_key.map(entry),
        topics: vec![SyncTopic::ReadState, SyncTopic::PageProgress],
        cursor: cursor.map(str::to_owned),
        limit: 200,
        watermark: None,
    }
}

fn pull(host: &FakeHost, request: &SyncPullRequest) -> SyncPullResponse {
    let response = sync::pull(host, request).unwrap();
    response.validate().expect("the SDK accepts the response");
    response
}

fn series_server() -> FakeHost {
    FakeHost::configured()
        .respond(
            Method::Get,
            &format!("{BASE}/api/v1/series/{SERIES}"),
            200,
            series_json(0).to_string(),
        )
        .respond(Method::Post, BOOKS_URL, 200, fixtures::PLATFORM_BOOKS_ALPHA)
}

#[test]
fn an_entry_pull_reports_every_book_with_its_real_state() {
    let host = series_server();
    let response = pull(&host, &pull_request(PullScope::Entry, Some(SERIES), None));
    assert_eq!(response.next_cursor, None);
    assert_eq!(response.entries.len(), 1);
    let state = &response.entries[0];
    assert_eq!(state.entry, entry(SERIES));
    // Komga has no library membership to report, and categories were not asked for: unknown,
    // never false. The stub carries what the series list already held.
    assert_eq!((state.in_library, &state.category_ids), (None, &None));
    let stub = state.stub.as_ref().expect("a stub");
    assert_eq!(stub.title, "Alpha Series");
    assert_eq!(stub.status, ito_rs::sync::RemoteStatus::Ongoing);
    assert_eq!(
        stub.cover.as_deref(),
        Some("ito://com.atiinlabs.komga/api/v1/series/0SEZQMZQY1X1N/thumbnail")
    );
    assert!(state.chapters_complete);
    let keys: Vec<&str> = state.chapters.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys, [IN_PROGRESS, COMPLETED, UNREAD]);

    let [partial, done, unread] = &state.chapters[..] else {
        panic!("three chapters")
    };
    // Komga's page 2 is Ito's index 1.
    assert_eq!(
        (partial.read, partial.last_page, partial.page_count),
        (Some(false), Some(1), Some(5))
    );
    assert_eq!(partial.number, Some(1.0));
    // 2026-12-07T02:16:28Z
    assert_eq!(done.read, Some(true));
    assert_eq!(done.read_at_ms, Some(1_796_609_788_000));
    assert_eq!((done.last_page, done.page_count), (Some(4), Some(5)));
    // No progress is how Komga says unread; no page is claimed.
    assert_eq!(
        (unread.read, unread.read_at_ms, unread.last_page),
        (Some(false), None, None)
    );
    assert!(
        state
            .chapters
            .iter()
            .all(|chapter| chapter.bookmarked.is_none())
    );
}

#[test]
fn a_first_page_position_survives_the_conversion() {
    let mut books: Value = serde_json::from_str(fixtures::PLATFORM_BOOKS_ALPHA).unwrap();
    books["content"][0]["readProgress"]["page"] = json!(1);
    let host = series_server().respond(Method::Post, BOOKS_URL, 200, books.to_string());
    let response = pull(&host, &pull_request(PullScope::Entry, Some(SERIES), None));
    assert_eq!(response.entries[0].chapters[0].last_page, Some(0));
}

#[test]
fn only_the_requested_topics_are_reported() {
    let host = series_server();
    let mut request = pull_request(PullScope::Entry, Some(SERIES), None);
    request.topics = vec![SyncTopic::ReadState];
    let chapters = pull(&host, &request).entries.remove(0).chapters;
    assert!(
        chapters
            .iter()
            .all(|c| c.read.is_some() && c.last_page.is_none() && c.page_count.is_none())
    );
    request.topics = vec![SyncTopic::PageProgress];
    let chapters = pull(&host, &request).entries.remove(0).chapters;
    assert!(
        chapters
            .iter()
            .all(|c| c.read.is_none() && c.read_at_ms.is_none())
    );
    assert_eq!(chapters[0].last_page, Some(1));
}

#[test]
fn books_ito_cannot_open_and_text_pages_are_not_reported_as_komga_pages() {
    let mut books: Value = serde_json::from_str(fixtures::PLATFORM_BOOKS_ALPHA).unwrap();
    books["content"][0]["media"]["mediaProfile"] = json!("EPUB");
    books["content"][0]["media"]["epubDivinaCompatible"] = json!(false);
    books["content"][2]["media"]["status"] = json!("ERROR");
    let host = series_server().respond(Method::Post, BOOKS_URL, 200, books.to_string());
    let chapters = pull(&host, &pull_request(PullScope::Entry, Some(SERIES), None))
        .entries
        .remove(0)
        .chapters;
    // The unreadable book is not an Ito chapter; the text EPUB keeps its read state only.
    assert_eq!(chapters.len(), 2);
    assert_eq!(
        (
            chapters[0].read,
            chapters[0].last_page,
            chapters[0].page_count
        ),
        (Some(false), None, None)
    );
}

#[test]
fn a_listing_that_may_be_incomplete_is_an_error_not_a_smaller_series() {
    let alpha: Value = serde_json::from_str(fixtures::PLATFORM_BOOKS_ALPHA).unwrap();
    let request = pull_request(PullScope::Entry, Some(SERIES), None);

    // More is promised and nothing comes.
    let mut empty_next = alpha.clone();
    empty_next["content"] = json!([]);
    empty_next["last"] = json!(false);
    // A book repeated, as an unstable sort across pages would do.
    let mut repeated = alpha.clone();
    let first = repeated["content"][0].clone();
    repeated["content"].as_array_mut().unwrap().push(first);
    // Fewer books than the server says match.
    let mut short = alpha.clone();
    short["totalElements"] = json!(7);
    for body in [empty_next, repeated, short] {
        let host = series_server().respond(Method::Post, BOOKS_URL, 200, body.to_string());
        let error = sync::pull(&host, &request).unwrap_err();
        assert!(matches!(error, Failure::Other(_)));
    }
}

#[test]
fn an_entry_pull_needs_an_existing_series_and_no_cursor() {
    let host = FakeHost::configured().respond(
        Method::Get,
        &format!("{BASE}/api/v1/series/{SERIES}"),
        404,
        "private-content",
    );
    let error = Error::from(
        sync::pull(&host, &pull_request(PullScope::Entry, Some(SERIES), None)).unwrap_err(),
    );
    assert_eq!(error.category(), ErrorCategory::NotFound);

    // A series in Komga's trash is gone as far as Ito is concerned.
    let mut trashed = series_json(0);
    trashed["deleted"] = json!(true);
    let host = FakeHost::configured().respond(
        Method::Get,
        &format!("{BASE}/api/v1/series/{SERIES}"),
        200,
        trashed.to_string(),
    );
    let error = Error::from(
        sync::pull(&host, &pull_request(PullScope::Entry, Some(SERIES), None)).unwrap_err(),
    );
    assert_eq!(error.category(), ErrorCategory::NotFound);

    let host = series_server();
    for request in [
        pull_request(PullScope::Entry, None, None),
        pull_request(PullScope::Entry, Some(SERIES), Some("1")),
        pull_request(PullScope::Entry, Some("../x"), None),
    ] {
        assert!(sync::pull(&host, &request).is_err());
    }
    let mut request = pull_request(PullScope::Entry, Some(SERIES), None);
    request.limit = 0;
    assert!(sync::pull(&host, &request).is_err());
    assert!(host.requests().is_empty());
}

const SERIES_LIST_URL: &str = "https://komga.test/api/v1/series/list?page=0&size=20&sort=metadata.titleSort,asc&sort=created,asc";

fn beta_books() -> String {
    let mut books: Value = serde_json::from_str(fixtures::PLATFORM_BOOKS_ALPHA).unwrap();
    let mut book = books["content"][0].clone();
    book["id"] = json!("BETA_ONE");
    book["seriesId"] = json!(BETA);
    book["readProgress"]["page"] = json!(1);
    books["content"] = json!([book]);
    books["totalElements"] = json!(1);
    books.to_string()
}

#[test]
fn a_library_pull_reads_the_books_of_series_with_progress_and_skips_the_rest() {
    // Gamma has no progress at all, so a request for its books is not scripted and would fail.
    let host = FakeHost::configured()
        .respond(
            Method::Post,
            SERIES_LIST_URL,
            200,
            fixtures::PLATFORM_SERIES_LIST,
        )
        .respond_to_body(
            Method::Post,
            BOOKS_URL,
            SERIES,
            200,
            fixtures::PLATFORM_BOOKS_ALPHA,
        )
        .respond_to_body(Method::Post, BOOKS_URL, BETA, 200, beta_books());
    let response = pull(&host, &pull_request(PullScope::Library, None, None));
    assert_eq!(response.next_cursor, None);
    assert_eq!(response.watermark, None);
    let keys: Vec<&str> = response
        .entries
        .iter()
        .map(|e| e.entry.key.as_str())
        .collect();
    assert_eq!(keys, [SERIES, BETA]);
    assert_eq!(response.entries[1].chapters[0].last_page, Some(0));
    assert!(
        response
            .entries
            .iter()
            .all(|e| e.chapters_complete && e.in_library.is_none())
    );
}

#[test]
fn a_library_pull_pages_with_a_cursor_and_rejects_a_bad_one() {
    let mut first_page: Value = serde_json::from_str(fixtures::PLATFORM_SERIES_LIST).unwrap();
    first_page["content"] = json!([series_json(2)]);
    first_page["last"] = json!(false);
    let host =
        FakeHost::configured().respond(Method::Post, SERIES_LIST_URL, 200, first_page.to_string());
    let response = pull(&host, &pull_request(PullScope::Library, None, None));
    assert!(response.entries.is_empty());
    assert_eq!(response.next_cursor.as_deref(), Some("1"));

    let host = FakeHost::configured().respond(
        Method::Post,
        "https://komga.test/api/v1/series/list?page=1&size=20&sort=metadata.titleSort,asc&sort=created,asc",
        200,
        fixtures::PLATFORM_SERIES_LIST,
    );
    // The second page is Komga's page index 1; the last page ends the run.
    let mut second = pull_request(PullScope::Library, None, Some("1"));
    second.limit = 20;
    let host = host
        .respond_to_body(
            Method::Post,
            BOOKS_URL,
            SERIES,
            200,
            fixtures::PLATFORM_BOOKS_ALPHA,
        )
        .respond_to_body(Method::Post, BOOKS_URL, BETA, 200, beta_books());
    assert_eq!(pull(&host, &second).next_cursor, None);

    let mut stuck: Value = serde_json::from_str(fixtures::PLATFORM_SERIES_LIST).unwrap();
    stuck["content"] = json!([]);
    stuck["last"] = json!(false);
    let host =
        FakeHost::configured().respond(Method::Post, SERIES_LIST_URL, 200, stuck.to_string());
    assert!(sync::pull(&host, &pull_request(PullScope::Library, None, None)).is_err());

    for cursor in ["x", "-1", "1.5", ""] {
        let host = FakeHost::configured();
        assert!(sync::pull(&host, &pull_request(PullScope::Library, None, Some(cursor))).is_err());
        assert!(host.requests().is_empty(), "{cursor:?}");
    }
}
