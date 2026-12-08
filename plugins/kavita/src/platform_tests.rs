//! Sync: read state, page progress and Want to Read, pushed and pulled.

use ito_rs::sync::{
    ChapterRef, EntryRef, ErrorCategoryWire, EventOutcome, MediaKindWire, PullScope, ReadOrigin,
    SyncEvent, SyncEventEnvelope, SyncPullRequest, SyncPushRequest, SyncPushResponse, SyncTopic,
};
use ito_rs::wire::Envelope;
use serde_json::{Value, json};

use crate::host::Method;
use crate::sync;
use crate::testing::{BASE, FakeHost, fixtures, pagination};

const ALPHA: &str = "1";

fn entry(key: &str) -> EntryRef {
    EntryRef {
        kind: MediaKindWire::Manga,
        key: key.to_owned(),
    }
}

fn chapter(key: &str) -> ChapterRef {
    ChapterRef {
        key: key.to_owned(),
        number: None,
    }
}

fn push_request(series: &str, events: Vec<SyncEvent>) -> SyncPushRequest {
    SyncPushRequest {
        v: 1,
        now_ms: 0,
        entry: entry(series),
        events: events
            .into_iter()
            .enumerate()
            .map(|(index, event)| SyncEventEnvelope {
                id: index as u64 + 1,
                event,
            })
            .collect(),
    }
}

fn read_event(key: &str, read: bool, origin: ReadOrigin) -> SyncEvent {
    SyncEvent::ChapterRead {
        chapter: chapter(key),
        read,
        at_ms: 0,
        origin,
    }
}

fn progress_event(key: &str, page: u32, page_count: Option<u32>) -> SyncEvent {
    SyncEvent::PageProgress {
        chapter: chapter(key),
        page,
        page_count,
        at_ms: 0,
    }
}

/// The captured chapter 1 (Alpha v01, five pages) with `pages_read` pages read.
fn chapter_one(pages_read: i64) -> String {
    let mut chapter: Value = serde_json::from_str(fixtures::CHAPTER_1).unwrap();
    chapter["pagesRead"] = json!(pages_read);
    chapter.to_string()
}

const CHAPTER_ONE: &str = "/api/Chapter?chapterId=1";
const DETAIL_ONE: &str = "/api/Series/series-detail?seriesId=1";
const SERIES_ONE: &str = "/api/Series/1";

/// A host that knows chapter 1 and answers its reads in turn: `states` are the pages read the
/// server reports on each successive read.
fn chapter_host(states: &[i64]) -> FakeHost {
    let bodies: Vec<String> = states.iter().map(|read| chapter_one(*read)).collect();
    let turns: Vec<(i32, &str)> = bodies.iter().map(|body| (200, body.as_str())).collect();
    FakeHost::configured()
        .respond_in_turn(Method::Get, &format!("{BASE}{CHAPTER_ONE}"), &turns)
        .json(Method::Get, DETAIL_ONE, fixtures::DETAIL_1)
        .json(Method::Get, SERIES_ONE, fixtures::SERIES_1)
        .respond(
            Method::Post,
            &format!("{BASE}/api/Reader/mark-chapter-read"),
            200,
            "",
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/Reader/mark-multiple-unread"),
            200,
            "",
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/Reader/progress"),
            200,
            "",
        )
}

fn push(host: &FakeHost, series: &str, events: Vec<SyncEvent>) -> SyncPushResponse {
    sync::push(host, &push_request(series, events)).expect("a push response")
}

fn outcomes(response: &SyncPushResponse) -> Vec<EventOutcome> {
    response.results.iter().map(|r| r.outcome.clone()).collect()
}

/// Whether the host was ever asked for `chapter-info`, which makes Kavita extract the chapter.
fn asked_chapter_info(host: &FakeHost) -> bool {
    host.calls()
        .iter()
        .any(|call| call.contains("chapter-info"))
}

fn writes(host: &FakeHost) -> Vec<String> {
    host.calls()
        .into_iter()
        .filter(|call| call.starts_with("Post"))
        .collect()
}

fn write_body(host: &FakeHost, path: &str) -> Value {
    let request = host
        .requests()
        .into_iter()
        .find(|request| request.url.ends_with(path))
        .unwrap_or_else(|| panic!("no request to {path}"));
    serde_json::from_slice(request.body.as_deref().expect("a body")).unwrap()
}

#[test]
fn the_plugin_declares_what_it_syncs_and_nothing_it_cannot() {
    let info = sync::info();
    info.validate().unwrap();
    let topics = [
        SyncTopic::Library,
        SyncTopic::Categories,
        SyncTopic::ReadState,
        SyncTopic::PageProgress,
    ];
    assert_eq!(info.push_topics, topics);
    assert_eq!(info.pull_topics, topics);
    // One flag per chapter cannot stand for Kavita's per-page bookmarks.
    assert!(!info.push_topics.contains(&SyncTopic::Bookmarks));
    assert_eq!(info.max_events_per_push, Some(20));
}

// ---- push: read state -------------------------------------------------------------------------

#[test]
fn marking_a_chapter_read_completes_it_and_reads_the_result_back() {
    let host = chapter_host(&[2, 5]);
    let response = push(
        &host,
        ALPHA,
        vec![read_event("1", true, ReadOrigin::Manual)],
    );
    assert_eq!(outcomes(&response), [EventOutcome::Ok]);
    assert_eq!(
        host.calls(),
        [
            "Get /api/Series/series-detail?seriesId=1",
            "Get /api/Chapter?chapterId=1",
            "Post /api/Reader/mark-chapter-read",
            "Get /api/Chapter?chapterId=1",
        ]
    );
    assert!(!asked_chapter_info(&host));
    assert_eq!(
        write_body(&host, "/mark-chapter-read"),
        json!({ "seriesId": 1, "chapterId": 1 })
    );
}

#[test]
fn a_chapter_that_is_already_read_is_not_written_again() {
    let host = chapter_host(&[5]);
    let response = push(
        &host,
        ALPHA,
        vec![read_event("1", true, ReadOrigin::Manual)],
    );
    assert_eq!(outcomes(&response), [EventOutcome::AlreadyApplied]);
    assert!(writes(&host).is_empty());
}

#[test]
fn a_write_kavita_does_not_show_is_an_unconfirmed_error_not_a_success() {
    let host = chapter_host(&[2]);
    let response = push(
        &host,
        ALPHA,
        vec![read_event("1", true, ReadOrigin::Manual)],
    );
    let result = &response.results[0];
    assert_eq!(result.outcome, EventOutcome::Error);
    assert_eq!(result.code.as_deref(), Some("remote.not_acknowledged"));
    assert_eq!(result.category, Some(ErrorCategoryWire::Other));
}

#[test]
fn only_the_users_own_unread_resets_progress() {
    let host = chapter_host(&[2]);
    let response = push(
        &host,
        ALPHA,
        vec![read_event("1", false, ReadOrigin::MarkPrevious)],
    );
    assert_eq!(outcomes(&response), [EventOutcome::Unsupported]);
    assert!(writes(&host).is_empty());

    let host = chapter_host(&[2, 0]);
    let response = push(
        &host,
        ALPHA,
        vec![read_event("1", false, ReadOrigin::Manual)],
    );
    assert_eq!(outcomes(&response), [EventOutcome::Ok]);
    assert_eq!(
        write_body(&host, "/mark-multiple-unread"),
        json!({ "seriesId": 1, "volumeIds": [], "chapterIds": [1] })
    );

    let host = chapter_host(&[0]);
    let response = push(
        &host,
        ALPHA,
        vec![read_event("1", false, ReadOrigin::Manual)],
    );
    assert_eq!(outcomes(&response), [EventOutcome::AlreadyApplied]);
    assert!(writes(&host).is_empty());
}

// ---- push: page progress ----------------------------------------------------------------------

#[test]
fn page_progress_moves_forward_and_is_confirmed() {
    let host = chapter_host(&[2, 3]);
    let response = push(&host, ALPHA, vec![progress_event("1", 3, Some(5))]);
    assert_eq!(outcomes(&response), [EventOutcome::Ok]);
    // Ito's page index is Kavita's pageNum; the ids come from the chapter's own record.
    assert_eq!(
        write_body(&host, "/api/Reader/progress"),
        json!({ "volumeId": 1, "chapterId": 1, "pageNum": 3, "seriesId": 1, "libraryId": 1 })
    );
    // The place comes from the series' own detail and record: chapter-info would make Kavita
    // extract the chapter's archive.
    assert_eq!(
        host.calls(),
        [
            "Get /api/Series/series-detail?seriesId=1",
            "Get /api/Chapter?chapterId=1",
            "Get /api/Series/1",
            "Post /api/Reader/progress",
            "Get /api/Chapter?chapterId=1",
        ]
    );
}

#[test]
fn a_batch_reads_the_series_detail_and_record_once() {
    let host = chapter_host(&[1, 2, 2, 3]);
    let response = push(
        &host,
        ALPHA,
        vec![
            progress_event("1", 2, Some(5)),
            progress_event("1", 3, Some(5)),
        ],
    );
    assert_eq!(outcomes(&response), [EventOutcome::Ok, EventOutcome::Ok]);
    let count = |path: &str| {
        host.calls()
            .iter()
            .filter(|call| call.ends_with(path))
            .count()
    };
    assert_eq!(count("series-detail?seriesId=1"), 1);
    assert_eq!(count("/api/Series/1"), 1);
    assert!(!asked_chapter_info(&host));
}

#[test]
fn page_progress_never_lowers_a_page_or_touches_a_read_chapter() {
    for (state, page) in [(3, 3), (3, 1), (5, 4)] {
        let host = chapter_host(&[state]);
        let response = push(&host, ALPHA, vec![progress_event("1", page, Some(5))]);
        assert_eq!(
            outcomes(&response),
            [EventOutcome::AlreadyApplied],
            "{state} {page}"
        );
        assert!(writes(&host).is_empty());
    }
}

#[test]
fn page_progress_for_another_file_or_past_the_end_is_refused() {
    let host = chapter_host(&[2]);
    let response = push(&host, ALPHA, vec![progress_event("1", 1, Some(9))]);
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("page_count.mismatch")
    );

    let host = chapter_host(&[2]);
    let response = push(&host, ALPHA, vec![progress_event("1", 5, Some(5))]);
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("page.out_of_range")
    );
    assert!(writes(&host).is_empty());
}

#[test]
fn an_epub_read_as_text_has_no_page_progress_on_kavita() {
    let host = FakeHost::configured()
        .json(
            Method::Get,
            "/api/Chapter?chapterId=17",
            fixtures::CHAPTER_17,
        )
        .json(
            Method::Get,
            "/api/Series/series-detail?seriesId=4",
            fixtures::DETAIL_4,
        );
    let response = push(&host, "4", vec![progress_event("17", 1, None)]);
    assert_eq!(outcomes(&response), [EventOutcome::Unsupported]);
    assert!(writes(&host).is_empty());
    assert!(!asked_chapter_info(&host));
}

#[test]
fn a_chapter_of_another_title_is_refused_and_the_rest_of_the_batch_waits() {
    // Series 2 exists and does not hold chapter 1.
    let host = chapter_host(&[2, 5]).json(
        Method::Get,
        "/api/Series/series-detail?seriesId=2",
        fixtures::DETAIL_6,
    );
    let response = push(
        &host,
        "2",
        vec![
            read_event("1", true, ReadOrigin::Manual),
            read_event("1", true, ReadOrigin::Manual),
        ],
    );
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("chapter.not_in_entry")
    );
    assert_eq!(response.results[1].category, response.results[0].category);
    assert_eq!(
        response.results[1].code.as_deref(),
        Some("previous.not_applied")
    );
    assert!(writes(&host).is_empty());
    assert!(!asked_chapter_info(&host));
}

#[test]
fn events_after_a_failure_are_skipped_with_the_category_of_that_failure() {
    // A dropped connection on the first event is retryable, so the skipped ones must retry
    // with it instead of pausing the entry.
    let host = FakeHost::configured().fail(Method::Get, &format!("{BASE}{DETAIL_ONE}"));
    let response = push(
        &host,
        ALPHA,
        vec![
            read_event("1", true, ReadOrigin::Manual),
            progress_event("1", 2, Some(5)),
            SyncEvent::LibraryAdded { at_ms: 0 },
        ],
    );
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("remote.unreachable")
    );
    for result in &response.results {
        assert_eq!(result.outcome, EventOutcome::Error);
        assert_eq!(result.category, Some(ErrorCategoryWire::Network));
    }
    assert_eq!(
        response.results[2].code.as_deref(),
        Some("previous.not_applied")
    );

    // A server error is a server error all the way down.
    let host = FakeHost::configured().respond(Method::Get, &format!("{BASE}{DETAIL_ONE}"), 500, "");
    let response = push(
        &host,
        ALPHA,
        vec![
            read_event("1", true, ReadOrigin::Manual),
            read_event("1", true, ReadOrigin::Manual),
        ],
    );
    assert_eq!(
        response.results[1].category,
        Some(ErrorCategoryWire::Server)
    );
    assert_eq!(
        response.results[1].code.as_deref(),
        Some("previous.not_applied")
    );
}

#[test]
fn a_read_back_that_fails_after_an_acknowledged_write_is_unconfirmed_not_unreachable() {
    for failure in [(500, ""), (200, "not json"), (401, ""), (404, "")] {
        let host = chapter_host(&[2])
            .respond_in_turn(
                Method::Get,
                &format!("{BASE}{CHAPTER_ONE}"),
                &[(200, &chapter_one(2)), failure],
            )
            .respond(
                Method::Post,
                "https://kavita.test/api/Plugin/authenticate?apiKey=test-api-key&pluginName=Ito",
                401,
                "",
            );
        let response = push(
            &host,
            ALPHA,
            vec![read_event("1", true, ReadOrigin::Manual)],
        );
        let result = &response.results[0];
        assert_eq!(result.outcome, EventOutcome::Error, "{failure:?}");
        assert_eq!(result.code.as_deref(), Some("remote.not_acknowledged"));
        assert_eq!(result.category, Some(ErrorCategoryWire::Other));
        let marked = host
            .calls()
            .iter()
            .filter(|call| call.ends_with("/mark-chapter-read"))
            .count();
        assert_eq!(marked, 1, "the write went through once");
    }
}

#[test]
fn a_want_to_read_read_back_that_fails_is_unconfirmed_not_unreachable() {
    let host = wanted_host(&["false"]).respond_in_turn(
        Method::Get,
        &format!("{BASE}/api/want-to-read?seriesId=1"),
        &[(200, "false"), (500, "")],
    );
    let response = push(&host, ALPHA, vec![SyncEvent::LibraryAdded { at_ms: 0 }]);
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("remote.not_acknowledged")
    );
    assert_eq!(response.results[0].category, Some(ErrorCategoryWire::Other));
}

#[test]
fn a_rejected_sign_in_is_reported_per_event_without_leaking_anything() {
    let host = FakeHost::configured()
        .respond(
            Method::Get,
            &format!("{BASE}{DETAIL_ONE}"),
            401,
            "secret body",
        )
        .respond(
            Method::Post,
            "https://kavita.test/api/Plugin/authenticate?apiKey=test-api-key&pluginName=Ito",
            401,
            "",
        );
    let response = push(
        &host,
        ALPHA,
        vec![read_event("1", true, ReadOrigin::Manual)],
    );
    let result = &response.results[0];
    assert_eq!(result.category, Some(ErrorCategoryWire::Unauthorized));
    assert_eq!(result.code.as_deref(), Some("remote.rejected"));
    assert!(!format!("{response:?}").contains("secret"));
}

#[test]
fn invalid_requests_are_refused_before_anything_is_read() {
    let host = FakeHost::configured();
    let mut request = push_request(ALPHA, Vec::new());
    request.v = 2;
    assert!(sync::push(&host, &request).is_err());
    let mut request = push_request(ALPHA, Vec::new());
    request.entry.kind = MediaKindWire::Anime;
    assert!(sync::push(&host, &request).is_err());
    assert!(sync::push(&host, &push_request("abc", Vec::new())).is_err());
    let many = (0..21)
        .map(|_| read_event("1", true, ReadOrigin::Manual))
        .collect();
    assert!(sync::push(&host, &push_request(ALPHA, many)).is_err());
    assert!(host.requests().is_empty());
}

#[test]
fn bookmarks_and_future_events_are_unsupported_not_failures() {
    let host = FakeHost::configured();
    let response = push(
        &host,
        ALPHA,
        vec![
            SyncEvent::Bookmark {
                chapter: chapter("1"),
                bookmarked: true,
                at_ms: 0,
            },
            SyncEvent::Unknown,
        ],
    );
    assert_eq!(
        outcomes(&response),
        [EventOutcome::Unsupported, EventOutcome::Unsupported]
    );
    assert!(host.requests().is_empty());
}

// ---- push: library (Want to Read) -------------------------------------------------------------

fn wanted_host(states: &[&str]) -> FakeHost {
    let turns: Vec<(i32, &str)> = states.iter().map(|state| (200, *state)).collect();
    FakeHost::configured()
        .json(Method::Get, "/api/Series/1", fixtures::SERIES_1)
        .respond_in_turn(
            Method::Get,
            &format!("{BASE}/api/want-to-read?seriesId=1"),
            &turns,
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/want-to-read/add-series"),
            200,
            "",
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/want-to-read/remove-series"),
            200,
            "",
        )
}

#[test]
fn adding_a_title_to_the_library_puts_it_on_want_to_read_and_reads_it_back() {
    let host = wanted_host(&["false", "true"]);
    let response = push(&host, ALPHA, vec![SyncEvent::LibraryAdded { at_ms: 0 }]);
    assert_eq!(outcomes(&response), [EventOutcome::Ok]);
    assert_eq!(
        write_body(&host, "/add-series"),
        json!({ "seriesIds": [1] })
    );
}

#[test]
fn removing_a_title_takes_it_off_and_a_repeat_changes_nothing() {
    let host = wanted_host(&["true", "false"]);
    let response = push(&host, ALPHA, vec![SyncEvent::LibraryRemoved { at_ms: 0 }]);
    assert_eq!(outcomes(&response), [EventOutcome::Ok]);

    let host = wanted_host(&["false"]);
    let response = push(&host, ALPHA, vec![SyncEvent::LibraryRemoved { at_ms: 0 }]);
    assert_eq!(outcomes(&response), [EventOutcome::AlreadyApplied]);
    assert!(writes(&host).is_empty());

    let host = wanted_host(&["true"]);
    let response = push(&host, ALPHA, vec![SyncEvent::LibraryAdded { at_ms: 0 }]);
    assert_eq!(outcomes(&response), [EventOutcome::AlreadyApplied]);
}

#[test]
fn a_series_kavita_does_not_have_is_never_added_because_kavita_would_answer_500() {
    let host =
        FakeHost::configured().respond(Method::Get, &format!("{BASE}/api/Series/9"), 404, "");
    let response = push(&host, "9", vec![SyncEvent::LibraryAdded { at_ms: 0 }]);
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("remote.not_found")
    );
    assert_eq!(
        response.results[0].category,
        Some(ErrorCategoryWire::NotFound)
    );
    assert!(writes(&host).is_empty());
}

#[test]
fn a_want_to_read_write_that_does_not_stick_is_unconfirmed() {
    let host = wanted_host(&["false", "false"]);
    let response = push(&host, ALPHA, vec![SyncEvent::LibraryAdded { at_ms: 0 }]);
    assert_eq!(response.results[0].outcome, EventOutcome::Error);
}

// ---- pull -------------------------------------------------------------------------------------

fn pull_request(scope: PullScope, key: Option<&str>, topics: &[SyncTopic]) -> SyncPullRequest {
    SyncPullRequest {
        v: 1,
        now_ms: 0,
        scope,
        entry: key.map(entry),
        topics: topics.to_vec(),
        cursor: None,
        limit: 20,
        watermark: None,
    }
}

const ALL_TOPICS: [SyncTopic; 4] = [
    SyncTopic::Library,
    SyncTopic::Categories,
    SyncTopic::ReadState,
    SyncTopic::PageProgress,
];

fn entry_host() -> FakeHost {
    FakeHost::configured()
        .json(Method::Get, "/api/Series/1", fixtures::SERIES_1)
        .json(
            Method::Get,
            "/api/Series/metadata?seriesId=1",
            fixtures::METADATA_1,
        )
        .json(
            Method::Get,
            "/api/Series/series-detail?seriesId=1",
            fixtures::DETAIL_1,
        )
        .json(
            Method::Get,
            "/api/Collection/all-series?seriesId=1&ownedOnly=true",
            fixtures::COLLECTIONS_OF_SERIES_1,
        )
        .json(
            Method::Get,
            "/api/Collection?ownedOnly=true",
            fixtures::COLLECTIONS_OWNED,
        )
        .json(Method::Get, "/api/want-to-read?seriesId=1", "false")
}

#[test]
fn an_entry_pull_reports_progress_categories_and_library_state() {
    let host = entry_host();
    let request = pull_request(PullScope::Entry, Some(ALPHA), &ALL_TOPICS);
    let response = sync::pull(&host, &request).unwrap();
    response.validate().unwrap();

    let [state] = response.entries.as_slice() else {
        panic!("one entry expected");
    };
    assert_eq!(state.entry.key, "1");
    let stub = state.stub.as_ref().expect("a stub");
    assert_eq!(stub.title, "Alpha Series");
    assert_eq!(
        stub.cover.as_deref(),
        Some("ito://com.atiinlabs.kavita/api/Image/series-cover?seriesId=1")
    );
    assert_eq!(format!("{:?}", stub.status), "Ongoing");
    assert_eq!(state.in_library, Some(false));
    assert_eq!(state.category_ids, Some(vec!["6".to_owned()]));
    assert!(state.chapters_complete);

    let seen: Vec<_> = state
        .chapters
        .iter()
        .map(|c| (c.key.as_str(), c.read, c.last_page, c.page_count, c.number))
        .collect();
    assert_eq!(
        seen,
        [
            ("1", Some(false), Some(2), Some(5), None),
            ("2", Some(false), None, Some(5), None),
            ("3", Some(false), None, Some(5), None),
        ]
    );
    let categories = response.categories.expect("the categories list");
    assert_eq!(categories.len(), 1);
    assert_eq!(categories[0].name, "Favorites");
    assert_eq!(response.next_cursor, None);
}

#[test]
fn a_pull_only_reads_what_the_topics_ask_for() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Series/1", fixtures::SERIES_1)
        .json(
            Method::Get,
            "/api/Series/metadata?seriesId=1",
            fixtures::METADATA_1,
        )
        .json(
            Method::Get,
            "/api/Series/series-detail?seriesId=1",
            fixtures::DETAIL_1,
        );
    let request = pull_request(PullScope::Entry, Some(ALPHA), &[SyncTopic::ReadState]);
    let response = sync::pull(&host, &request).unwrap();
    assert_eq!(
        host.requests().len(),
        3,
        "no collection or Want to Read request"
    );
    // Nothing was asked about the library or categories, so they are unknown, not empty.
    assert_eq!(response.entries[0].in_library, None);
    assert_eq!(response.entries[0].category_ids, None);
    assert!(response.categories.is_none());
}

#[test]
fn a_pull_without_chapters_leaves_the_chapter_list_unknown() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Series/1", fixtures::SERIES_1)
        .json(
            Method::Get,
            "/api/Series/metadata?seriesId=1",
            fixtures::METADATA_1,
        )
        .json(Method::Get, "/api/want-to-read?seriesId=1", "true");
    let request = pull_request(PullScope::Entry, Some(ALPHA), &[SyncTopic::Library]);
    let state = &sync::pull(&host, &request).unwrap().entries[0];
    assert!(!state.chapters_complete && state.chapters.is_empty());
    assert_eq!(state.in_library, Some(true));
}

#[test]
fn a_finished_chapter_reports_its_last_page_and_when_it_was_read() {
    let detail = json!({
        "volumes": [{ "id": 4, "minNumber": 1, "chapters": [{
            "id": 4, "minNumber": -100000.0, "maxNumber": -100000.0, "pages": 5, "pagesRead": 5,
            "files": [{ "format": 1, "pages": 5 }],
            "lastReadingProgressUtc": "2026-12-08T17:45:19.5121665"
        }]}]
    })
    .to_string();
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Series/2", fixtures::SERIES_1)
        .json(
            Method::Get,
            "/api/Series/metadata?seriesId=2",
            fixtures::METADATA_2,
        )
        .json(Method::Get, "/api/Series/series-detail?seriesId=2", &detail);
    let request = pull_request(
        PullScope::Entry,
        Some("2"),
        &[SyncTopic::ReadState, SyncTopic::PageProgress],
    );
    // The series answered is Alpha, so the pull refuses to attribute it to entry 2.
    assert!(sync::pull(&host, &request).is_err());

    let host = FakeHost::configured()
        .respond(
            Method::Get,
            &format!("{BASE}/api/Series/2"),
            200,
            r#"{"id":2,"name":"Beta Series","libraryId":1}"#,
        )
        .json(
            Method::Get,
            "/api/Series/metadata?seriesId=2",
            fixtures::METADATA_2,
        )
        .json(Method::Get, "/api/Series/series-detail?seriesId=2", &detail);
    let state = &sync::pull(&host, &request).unwrap().entries[0];
    let chapter = &state.chapters[0];
    assert_eq!(chapter.read, Some(true));
    assert_eq!(
        chapter.last_page,
        Some(4),
        "a finished chapter rests on its last page"
    );
    assert_eq!(chapter.read_at_ms, Some(1_796_751_919_512));
    assert_eq!(
        format!("{:?}", state.stub.as_ref().unwrap().status),
        "Completed"
    );
}

#[test]
fn a_text_chapter_has_read_state_but_no_page_for_ito() {
    let detail = json!({
        "volumes": [{ "id": 14, "minNumber": 1, "chapters": [{
            "id": 17, "minNumber": -100000.0, "maxNumber": -100000.0, "pages": 3, "pagesRead": 1,
            "files": [{ "format": 3, "pages": 3 }]
        }]}]
    })
    .to_string();
    let host = FakeHost::configured()
        .respond(
            Method::Get,
            &format!("{BASE}/api/Series/4"),
            200,
            r#"{"id":4,"name":"Harbor Notes"}"#,
        )
        .json(
            Method::Get,
            "/api/Series/metadata?seriesId=4",
            fixtures::METADATA_2,
        )
        .json(Method::Get, "/api/Series/series-detail?seriesId=4", &detail);
    let request = pull_request(
        PullScope::Entry,
        Some("4"),
        &[SyncTopic::ReadState, SyncTopic::PageProgress],
    );
    let state = &sync::pull(&host, &request).unwrap().entries[0];
    let chapter = &state.chapters[0];
    assert_eq!(
        (chapter.read, chapter.last_page, chapter.page_count),
        (Some(false), None, None)
    );
}

fn library_host() -> FakeHost {
    let beta_detail = json!({
        "volumes": [{ "id": 4, "minNumber": 1, "chapters": [{
            "id": 4, "minNumber": -100000.0, "maxNumber": -100000.0, "pages": 5, "pagesRead": 5,
            "files": [{ "format": 1, "pages": 5 }]
        }]}]
    })
    .to_string();
    FakeHost::configured()
        .paged(
            Method::Post,
            "/api/Series/all-v2?PageNumber=1&PageSize=20",
            fixtures::SERIES_PAGE,
            &pagination(1, 20, 6, 1),
        )
        .json(
            Method::Get,
            "/api/Collection?ownedOnly=true",
            fixtures::COLLECTIONS_OWNED,
        )
        .paged(
            Method::Get,
            "/api/Series/series-by-collection?collectionId=6&PageNumber=1&PageSize=500",
            fixtures::COLLECTION_SERIES,
            &pagination(1, 500, 2, 1),
        )
        .paged(
            Method::Post,
            "/api/want-to-read/v2?PageNumber=1&PageSize=500",
            fixtures::WANT_TO_READ,
            &pagination(1, 500, 2, 1),
        )
        .json(
            Method::Get,
            "/api/Series/series-detail?seriesId=1",
            fixtures::DETAIL_1,
        )
        .json(
            Method::Get,
            "/api/Series/series-detail?seriesId=2",
            &beta_detail,
        )
        .json(
            Method::Get,
            "/api/Series/series-detail?seriesId=5",
            fixtures::DETAIL_5,
        )
}

#[test]
fn a_library_pull_reports_every_series_on_the_page_with_its_state() {
    let host = library_host();
    let request = pull_request(PullScope::Library, None, &ALL_TOPICS);
    let response = sync::pull(&host, &request).unwrap();
    response.validate().unwrap();
    assert_eq!(response.next_cursor, None);

    let seen: Vec<_> = response
        .entries
        .iter()
        .map(|state| {
            (
                state.entry.key.as_str(),
                state.in_library,
                state.category_ids.clone().unwrap(),
                state.chapters_complete,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("1", Some(false), vec!["6".to_owned()], true),
            ("2", Some(true), vec!["6".to_owned()], true),
            // Series nobody has read cost no request for their chapters.
            ("5", Some(false), vec![], true),
            ("3", Some(true), vec![], false),
            ("4", Some(false), vec![], false),
            ("6", Some(false), vec![], false),
        ]
    );
    assert!(
        !host
            .calls()
            .iter()
            .any(|call| call.contains("seriesId=3") || call.contains("seriesId=4")),
        "{:?}",
        host.calls()
    );
}

#[test]
fn a_library_pull_follows_kavitas_paging_with_a_cursor() {
    let host = FakeHost::configured()
        .paged(
            Method::Post,
            "/api/Series/all-v2?PageNumber=2&PageSize=100",
            fixtures::SERIES_PAGE,
            &pagination(2, 100, 250, 3),
        )
        .paged(
            Method::Post,
            "/api/want-to-read/v2?PageNumber=1&PageSize=500",
            "[]",
            &pagination(1, 500, 0, 1),
        );
    let mut request = pull_request(PullScope::Library, None, &[SyncTopic::Library]);
    request.cursor = Some("2:100".to_owned());
    request.limit = 100;
    let response = sync::pull(&host, &request).unwrap();
    assert_eq!(response.next_cursor.as_deref(), Some("3:100"));
    assert!(
        response
            .entries
            .iter()
            .all(|state| state.in_library == Some(false))
    );
}

#[test]
fn a_cursor_keeps_the_page_size_it_was_issued_with() {
    // The host now asks for fewer series, but page 2 of 100 is still the series 101 to 200.
    let host = FakeHost::configured()
        .paged(
            Method::Post,
            "/api/Series/all-v2?PageNumber=2&PageSize=100",
            fixtures::SERIES_PAGE,
            &pagination(2, 100, 250, 3),
        )
        .paged(
            Method::Post,
            "/api/want-to-read/v2?PageNumber=1&PageSize=500",
            "[]",
            &pagination(1, 500, 0, 1),
        );
    let mut request = pull_request(PullScope::Library, None, &[SyncTopic::Library]);
    request.cursor = Some("2:100".to_owned());
    request.limit = 20;
    let response = sync::pull(&host, &request).unwrap();
    assert_eq!(response.next_cursor.as_deref(), Some("3:100"));

    // The first page is cut at the host's limit and says so in the cursor it hands back.
    let host = FakeHost::configured()
        .paged(
            Method::Post,
            "/api/Series/all-v2?PageNumber=1&PageSize=50",
            fixtures::SERIES_PAGE,
            &pagination(1, 50, 120, 3),
        )
        .paged(
            Method::Post,
            "/api/want-to-read/v2?PageNumber=1&PageSize=500",
            "[]",
            &pagination(1, 500, 0, 1),
        );
    let mut request = pull_request(PullScope::Library, None, &[SyncTopic::Library]);
    request.limit = 50;
    let response = sync::pull(&host, &request).unwrap();
    assert_eq!(response.next_cursor.as_deref(), Some("2:50"));
}

#[test]
fn a_library_cursor_this_pull_could_not_have_issued_is_refused() {
    for cursor in [
        "2", "0:100", "1:0", "1:101", "x:1", "1:x", "100001:1", "-1:5", "1:2:3",
    ] {
        let host = FakeHost::configured();
        let mut request = pull_request(PullScope::Library, None, &[SyncTopic::Library]);
        request.cursor = Some(cursor.to_owned());
        assert!(sync::pull(&host, &request).is_err(), "{cursor}");
        assert!(host.requests().is_empty(), "{cursor}");
    }
    // A pull that reads chapters pages by 20, so a page of 100 is not one of its cursors.
    let host = FakeHost::configured();
    let mut request = pull_request(PullScope::Library, None, &ALL_TOPICS);
    request.cursor = Some("2:100".to_owned());
    assert!(sync::pull(&host, &request).is_err());
}

#[test]
fn too_many_collections_are_refused_before_any_membership_is_read() {
    let collections: Vec<Value> = (1..=257)
        .map(|id| json!({ "id": id, "title": format!("C{id}"), "itemCount": 1 }))
        .collect();
    let host = FakeHost::configured().json(
        Method::Get,
        "/api/Collection?ownedOnly=true",
        &Value::Array(collections).to_string(),
    );
    let request = pull_request(PullScope::Library, None, &[SyncTopic::Categories]);
    let failure = sync::pull(&host, &request).unwrap_err();
    assert!(matches!(
        failure,
        crate::error::Failure::Refused {
            code: "categories.too_many",
            ..
        }
    ));
    assert_eq!(host.calls(), ["Get /api/Collection?ownedOnly=true"]);
}

#[test]
fn a_truncated_want_to_read_listing_is_an_error_not_a_smaller_list() {
    // Kavita says there are three series but the pages add up to two.
    let host = FakeHost::configured()
        .paged(
            Method::Post,
            "/api/Series/all-v2?PageNumber=1&PageSize=100",
            fixtures::SERIES_PAGE,
            &pagination(1, 100, 6, 1),
        )
        .paged(
            Method::Post,
            "/api/want-to-read/v2?PageNumber=1&PageSize=500",
            fixtures::WANT_TO_READ,
            &pagination(1, 500, 3, 1),
        );
    let request = pull_request(PullScope::Library, None, &[SyncTopic::Library]);
    assert!(sync::pull(&host, &request).is_err());
}

#[test]
fn malformed_pull_requests_are_refused() {
    let host = FakeHost::configured();
    let mut cases = vec![
        pull_request(PullScope::Entry, None, &ALL_TOPICS),
        pull_request(PullScope::Unknown, None, &ALL_TOPICS),
        pull_request(PullScope::Library, None, &[SyncTopic::Unknown]),
    ];
    let mut zero = pull_request(PullScope::Library, None, &ALL_TOPICS);
    zero.limit = 0;
    cases.push(zero);
    let mut bad_cursor = pull_request(PullScope::Library, None, &ALL_TOPICS);
    bad_cursor.cursor = Some("zero".to_owned());
    cases.push(bad_cursor);
    let mut entry_cursor = pull_request(PullScope::Entry, Some(ALPHA), &ALL_TOPICS);
    entry_cursor.cursor = Some("1".to_owned());
    cases.push(entry_cursor);
    for request in cases {
        assert!(sync::pull(&host, &request).is_err(), "{request:?}");
    }
    assert!(host.requests().is_empty());
}
