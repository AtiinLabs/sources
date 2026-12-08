//! The actions, against a scripted Komga whose responses were captured from a disposable server.
//!
//! Every job answers 202 to say it was queued, so the outcome is `Started`; the tests pin that,
//! the endpoint each action calls, that nothing is sent for a request that was not asked for
//! properly, and that an account that can't administer the server sees those actions disabled.

use std::collections::BTreeMap;

use ito_rs::Error;
use ito_rs::actions::{
    ActionDescriptor, ActionEffect, ActionOutcome, ActionRequest, ActionRisk, ActionTarget,
    ActionsResponse, InputValue,
};
use ito_rs::error::ErrorCategory;
use ito_rs::sync::{ChapterRef, EntryRef, MediaKindWire, SyncTopic};
use ito_rs::wire::Envelope;
use serde_json::{Value, json};

use crate::actions::{self, *};
use crate::host::Method;
use crate::testing::{BASE, FakeHost, fixtures, message};

const LIBRARY: &str = "0SEZQMZNY1J1K";
const SERIES: &str = "0SEZQMZQY1X1N";
const BOOK: &str = "0SEZQMZQY1X1P";
const OTHER_SERIES: &str = "0SEZQMZR21QP5";

fn url(path: &str) -> String {
    format!("{BASE}{path}")
}

fn with_account(host: FakeHost, fixture: &str) -> FakeHost {
    host.json(Method::Get, "/api/v2/users/me", fixture)
}

fn administrator() -> FakeHost {
    with_account(FakeHost::configured(), fixtures::USER_ADMIN)
}

fn standard_user() -> FakeHost {
    with_account(FakeHost::configured(), fixtures::USER_STANDARD)
}

/// A server old enough to have no v2 account API.
fn unknown_role() -> FakeHost {
    FakeHost::configured().respond(Method::Get, &url("/api/v2/users/me"), 404, "")
}

fn library_row() -> ActionTarget {
    ActionTarget::Row {
        page_id: "libraries".into(),
        row_id: LIBRARY.into(),
        params: BTreeMap::new(),
    }
}

fn entry_target() -> ActionTarget {
    ActionTarget::Entry {
        entry: entry(SERIES),
    }
}

fn chapter_target() -> ActionTarget {
    ActionTarget::Chapter {
        entry: entry(SERIES),
        chapter: ChapterRef {
            key: BOOK.into(),
            number: None,
        },
    }
}

fn server_page() -> ActionTarget {
    ActionTarget::Page {
        page_id: "server".into(),
        params: BTreeMap::new(),
    }
}

fn entry(key: &str) -> EntryRef {
    EntryRef {
        kind: MediaKindWire::Manga,
        key: key.into(),
    }
}

fn request(id: &str, target: ActionTarget, confirmed: bool) -> ActionRequest {
    ActionRequest {
        v: 1,
        now_ms: 1,
        target,
        action_id: id.into(),
        inputs: BTreeMap::new(),
        confirmed,
        invocation_id: None,
        continuation: None,
    }
}

fn ids(offered: &[ActionDescriptor]) -> Vec<&str> {
    offered.iter().map(|action| action.id.as_str()).collect()
}

fn library_json() -> String {
    let libraries: Value = serde_json::from_str(fixtures::PLATFORM_LIBRARIES).unwrap();
    libraries[0].to_string()
}

fn series_json(id: &str, read: i64, in_progress: i64, unread: i64) -> String {
    let list: Value = serde_json::from_str(fixtures::PLATFORM_SERIES_LIST).unwrap();
    let mut series = list["content"][0].clone();
    series["id"] = json!(id);
    series["booksCount"] = json!(read + in_progress + unread);
    series["booksReadCount"] = json!(read);
    series["booksInProgressCount"] = json!(in_progress);
    series["booksUnreadCount"] = json!(unread);
    series.to_string()
}

fn series_route(host: FakeHost, body: String) -> FakeHost {
    host.respond(
        Method::Get,
        &url(&format!("/api/v1/series/{SERIES}")),
        200,
        body,
    )
}

fn writes(host: &FakeHost) -> Vec<(Method, String)> {
    host.requests()
        .into_iter()
        .filter(|request| request.method != Method::Get)
        .map(|request| (request.method, request.url))
        .collect()
}

// ---- what is offered ------------------------------------------------------------------------

#[test]
fn a_library_row_offers_every_job_and_the_risky_ones_ask_first() {
    let host = administrator();
    let offered = actions::list(&host, &library_row()).unwrap();
    assert_eq!(
        ids(&offered),
        [
            SCAN,
            SCAN_DEEP,
            LIBRARY_ANALYZE,
            LIBRARY_REFRESH_METADATA,
            EMPTY_TRASH
        ]
    );
    let confirms: Vec<bool> = offered.iter().map(|a| a.confirm.is_some()).collect();
    assert_eq!(confirms, [false, true, false, false, true]);
    let trash = offered.iter().find(|a| a.id == EMPTY_TRASH).unwrap();
    assert_eq!(trash.risk, ActionRisk::Destructive);
    assert!(offered.iter().all(|action| action.enabled));
    ActionsResponse {
        v: 1,
        actions: offered,
    }
    .validate()
    .unwrap();
}

#[test]
fn a_series_a_book_and_the_server_offer_their_own_actions() {
    let host = administrator();
    let entry = actions::list(&host, &entry_target()).unwrap();
    assert_eq!(
        ids(&entry),
        [
            SERIES_MARK_READ,
            SERIES_MARK_UNREAD,
            SERIES_ANALYZE,
            SERIES_REFRESH_METADATA
        ]
    );
    // Resetting every book's position is destructive and says so before it runs.
    let unread = &entry[1];
    assert_eq!(unread.risk, ActionRisk::Destructive);
    assert!(unread.confirm.as_ref().unwrap().message.contains("page"));

    let chapter = actions::list(&host, &chapter_target()).unwrap();
    assert_eq!(ids(&chapter), [BOOK_ANALYZE, BOOK_REFRESH_METADATA]);

    for target in [ActionTarget::Source, server_page()] {
        let source = actions::list(&host, &target).unwrap();
        assert_eq!(ids(&source), [CLEAR_QUEUE]);
        let confirm = source[0].confirm.as_ref().unwrap();
        assert!(confirm.message.contains("everyone") || confirm.message.contains("other users"));
        assert_eq!(source[0].risk, ActionRisk::Destructive);
    }
    for offered in [entry, chapter] {
        ActionsResponse {
            v: 1,
            actions: offered,
        }
        .validate()
        .unwrap();
    }
}

#[test]
fn an_account_that_cannot_administer_sees_the_server_jobs_disabled_with_a_reason() {
    let host = standard_user();
    for target in [
        library_row(),
        chapter_target(),
        ActionTarget::Source,
        server_page(),
    ] {
        let offered = actions::list(&host, &target).unwrap();
        assert!(!offered.is_empty());
        for action in &offered {
            assert!(!action.enabled, "{}", action.id);
            assert_eq!(
                action.disabled_reason.as_deref(),
                Some("Needs a Komga administrator account.")
            );
        }
    }
    // Marking a series read or unread is the user's own, so it stays available.
    let entry = actions::list(&host, &entry_target()).unwrap();
    let enabled: Vec<(&str, bool)> = entry.iter().map(|a| (a.id.as_str(), a.enabled)).collect();
    assert_eq!(
        enabled,
        [
            (SERIES_MARK_READ, true),
            (SERIES_MARK_UNREAD, true),
            (SERIES_ANALYZE, false),
            (SERIES_REFRESH_METADATA, false)
        ]
    );
    ActionsResponse {
        v: 1,
        actions: entry,
    }
    .validate()
    .unwrap();
}

#[test]
fn a_server_that_cannot_name_the_role_keeps_the_jobs_available() {
    // Komga without the v2 account API: the role is unknown, and Komga's own 403 decides.
    let offered = actions::list(&unknown_role(), &library_row()).unwrap();
    assert!(offered.iter().all(|action| action.enabled));
}

#[test]
fn targets_without_actions_cost_no_request() {
    let host = FakeHost::configured();
    for target in [
        ActionTarget::Chapters {
            entry: entry(SERIES),
            chapters: vec![ChapterRef {
                key: BOOK.into(),
                number: None,
            }],
        },
        ActionTarget::Row {
            page_id: "collections".into(),
            row_id: "x".into(),
            params: BTreeMap::new(),
        },
        ActionTarget::Page {
            page_id: "libraries".into(),
            params: BTreeMap::new(),
        },
        ActionTarget::Unknown,
    ] {
        assert!(actions::list(&host, &target).unwrap().is_empty());
    }
    assert!(host.requests().is_empty());
}

// ---- jobs the server queues -----------------------------------------------------------------

#[test]
fn library_jobs_are_started_not_finished() {
    for (action, confirmed, endpoint) in [
        (SCAN, false, "scan"),
        (SCAN_DEEP, true, "scan?deep=true"),
        (LIBRARY_ANALYZE, false, "analyze"),
        (LIBRARY_REFRESH_METADATA, false, "metadata/refresh"),
        (EMPTY_TRASH, true, "empty-trash"),
    ] {
        let post = url(&format!("/api/v1/libraries/{LIBRARY}/{endpoint}"));
        let host = FakeHost::configured()
            .respond(
                Method::Get,
                &url(&format!("/api/v1/libraries/{LIBRARY}")),
                200,
                library_json(),
            )
            .respond(Method::Post, &post, 202, []);
        let result = actions::run(&host, request(action, library_row(), confirmed)).unwrap();
        result.validate().unwrap();
        assert_eq!(result.outcome, ActionOutcome::Started, "{action}");
        assert!(result.effects.is_empty());
        assert!(result.message.unwrap().contains("accepted"));
        assert_eq!(writes(&host), [(Method::Post, post)], "{action}");
        let sent = host.requests();
        assert!(sent.iter().all(|request| request.body.is_none()));
    }
}

#[test]
fn a_job_for_a_target_komga_does_not_have_is_never_reported_as_started() {
    // Komga answers 202 for a library or series analysis even when there is nothing to analyze.
    let host = FakeHost::configured().respond(
        Method::Get,
        &url(&format!("/api/v1/libraries/{LIBRARY}")),
        404,
        "private-content",
    );
    let error = Error::from(
        actions::run(&host, request(LIBRARY_ANALYZE, library_row(), false)).unwrap_err(),
    );
    assert_eq!(error.category(), ErrorCategory::NotFound);
    assert!(writes(&host).is_empty());

    let host = FakeHost::configured().respond(
        Method::Get,
        &url(&format!("/api/v1/series/{SERIES}")),
        404,
        "private-content",
    );
    let error = Error::from(
        actions::run(&host, request(SERIES_ANALYZE, entry_target(), false)).unwrap_err(),
    );
    assert_eq!(error.category(), ErrorCategory::NotFound);
    assert!(writes(&host).is_empty());

    // A series Komga moved to its trash is gone as far as Ito is concerned.
    let mut trashed: Value = serde_json::from_str(&series_json(SERIES, 0, 0, 3)).unwrap();
    trashed["deleted"] = json!(true);
    let host = series_route(FakeHost::configured(), trashed.to_string());
    let error = Error::from(
        actions::run(
            &host,
            request(SERIES_REFRESH_METADATA, entry_target(), false),
        )
        .unwrap_err(),
    );
    assert_eq!(error.category(), ErrorCategory::NotFound);
    assert!(writes(&host).is_empty());
}

#[test]
fn a_job_is_only_reported_when_komga_answers_202() {
    let get = |host: FakeHost| {
        host.respond(
            Method::Get,
            &url(&format!("/api/v1/libraries/{LIBRARY}")),
            200,
            library_json(),
        )
    };
    let post = url(&format!("/api/v1/libraries/{LIBRARY}/scan"));
    // A gateway's sign-in page is a 2xx that Komga never sent.
    let host =
        get(FakeHost::configured()).respond(Method::Post, &post, 200, "<html>sign in</html>");
    assert!(actions::run(&host, request(SCAN, library_row(), false)).is_err());

    let host = get(FakeHost::configured()).respond(Method::Post, &post, 403, "private-content");
    let error = Error::from(actions::run(&host, request(SCAN, library_row(), false)).unwrap_err());
    assert_eq!(error.category(), ErrorCategory::Unauthorized);
    let text = message(error);
    assert!(
        text.contains("administrator") && text.contains("403"),
        "{text}"
    );
    assert!(!text.contains("private-content"));

    let host = get(FakeHost::configured()).respond(Method::Post, &post, 500, "private-content");
    let error = Error::from(actions::run(&host, request(SCAN, library_row(), false)).unwrap_err());
    assert_eq!(error.category(), ErrorCategory::Server);
}

#[test]
fn a_series_job_reads_the_series_then_queues_it() {
    for (action, endpoint) in [
        (SERIES_ANALYZE, "analyze"),
        (SERIES_REFRESH_METADATA, "metadata/refresh"),
    ] {
        let post = url(&format!("/api/v1/series/{SERIES}/{endpoint}"));
        let host = series_route(FakeHost::configured(), series_json(SERIES, 1, 1, 1)).respond(
            Method::Post,
            &post,
            202,
            [],
        );
        let result = actions::run(&host, request(action, entry_target(), false)).unwrap();
        assert_eq!(result.outcome, ActionOutcome::Started, "{action}");
        assert_eq!(writes(&host), [(Method::Post, post)]);
    }
}

#[test]
fn a_book_job_checks_the_book_belongs_to_the_series_ito_named() {
    for (action, endpoint) in [
        (BOOK_ANALYZE, "analyze"),
        (BOOK_REFRESH_METADATA, "metadata/refresh"),
    ] {
        let post = url(&format!("/api/v1/books/{BOOK}/{endpoint}"));
        let host = FakeHost::configured()
            .respond(
                Method::Get,
                &url(&format!("/api/v1/books/{BOOK}")),
                200,
                fixtures::PLATFORM_BOOK_IN_PROGRESS,
            )
            .respond(Method::Post, &post, 202, []);
        let result = actions::run(&host, request(action, chapter_target(), false)).unwrap();
        assert_eq!(result.outcome, ActionOutcome::Started, "{action}");
        assert_eq!(writes(&host), [(Method::Post, post)]);
    }

    // The same book named under another series is not the target Ito described.
    let host = FakeHost::configured().respond(
        Method::Get,
        &url(&format!("/api/v1/books/{BOOK}")),
        200,
        fixtures::PLATFORM_BOOK_IN_PROGRESS,
    );
    let wrong = ActionTarget::Chapter {
        entry: entry(OTHER_SERIES),
        chapter: ChapterRef {
            key: BOOK.into(),
            number: None,
        },
    };
    assert!(actions::run(&host, request(BOOK_ANALYZE, wrong, false)).is_err());
    assert!(writes(&host).is_empty());
}

// ---- reading state --------------------------------------------------------------------------

#[test]
fn marking_a_series_read_asks_for_the_progress_back() {
    let post = url(&format!("/api/v1/series/{SERIES}/read-progress"));
    let host = series_route(FakeHost::configured(), series_json(SERIES, 1, 1, 1)).respond(
        Method::Post,
        &post,
        204,
        [],
    );
    let result = actions::run(&host, request(SERIES_MARK_READ, entry_target(), false)).unwrap();
    result.validate().unwrap();
    assert_eq!(result.outcome, ActionOutcome::Done);
    assert_eq!(
        result.effects,
        [ActionEffect::PullSync {
            topics: vec![SyncTopic::ReadState, SyncTopic::PageProgress]
        }]
    );
    assert_eq!(writes(&host), [(Method::Post, post)]);
    assert!(host.requests().iter().all(|request| request.body.is_none()));
}

#[test]
fn a_series_that_is_already_read_is_left_alone() {
    // Komga answers 204 for anything, so a write that changes nothing is skipped.
    let host = series_route(FakeHost::configured(), series_json(SERIES, 3, 0, 0));
    let result = actions::run(&host, request(SERIES_MARK_READ, entry_target(), false)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::NoChange);
    assert!(result.effects.is_empty());

    let host = series_route(FakeHost::configured(), series_json(SERIES, 0, 0, 3));
    let result = actions::run(&host, request(SERIES_MARK_UNREAD, entry_target(), true)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::NoChange);
    assert!(writes(&host).is_empty());
}

#[test]
fn marking_a_series_unread_needs_the_confirmation_and_deletes_the_progress() {
    let delete = url(&format!("/api/v1/series/{SERIES}/read-progress"));
    let host = series_route(FakeHost::configured(), series_json(SERIES, 1, 1, 1)).respond(
        Method::Delete,
        &delete,
        204,
        [],
    );
    // The host confirms before it asks; a request that skipped that does nothing.
    assert!(actions::run(&host, request(SERIES_MARK_UNREAD, entry_target(), false)).is_err());
    assert!(host.requests().is_empty());

    let result = actions::run(&host, request(SERIES_MARK_UNREAD, entry_target(), true)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::Done);
    assert_eq!(writes(&host), [(Method::Delete, delete)]);
}

#[test]
fn a_series_write_must_be_the_empty_204_komga_documents() {
    let post = url(&format!("/api/v1/series/{SERIES}/read-progress"));
    let host = series_route(FakeHost::configured(), series_json(SERIES, 0, 0, 3)).respond(
        Method::Post,
        &post,
        200,
        "<html>sign in</html>",
    );
    assert!(actions::run(&host, request(SERIES_MARK_READ, entry_target(), false)).is_err());
}

// ---- the task queue -------------------------------------------------------------------------

#[test]
fn clearing_the_queue_reports_how_many_tasks_were_dropped() {
    let delete = url("/api/v1/tasks");
    for (body, outcome, text) in [
        ("3", ActionOutcome::Done, "dropped 3 queued tasks"),
        ("1\n", ActionOutcome::Done, "dropped 1 queued task."),
        ("0", ActionOutcome::NoChange, "already empty"),
        ("", ActionOutcome::Done, "cleared its task queue"),
    ] {
        let host = FakeHost::configured().respond(Method::Delete, &delete, 200, body);
        for target in [ActionTarget::Source, server_page()] {
            let result = actions::run(&host, request(CLEAR_QUEUE, target, true)).unwrap();
            result.validate().unwrap();
            assert_eq!(result.outcome, outcome, "{body:?}");
            assert!(
                result.message.as_deref().unwrap().contains(text),
                "{body:?}"
            );
        }
        assert_eq!(
            writes(&host),
            [
                (Method::Delete, delete.clone()),
                (Method::Delete, delete.clone())
            ]
        );
    }
}

#[test]
fn clearing_the_queue_asks_first_and_needs_an_administrator() {
    let delete = url("/api/v1/tasks");
    let host = FakeHost::configured().respond(Method::Delete, &delete, 200, "3");
    assert!(actions::run(&host, request(CLEAR_QUEUE, ActionTarget::Source, false)).is_err());
    assert!(host.requests().is_empty());

    let host = FakeHost::configured().respond(Method::Delete, &delete, 403, "private-content");
    let error = Error::from(
        actions::run(&host, request(CLEAR_QUEUE, ActionTarget::Source, true)).unwrap_err(),
    );
    assert_eq!(error.category(), ErrorCategory::Unauthorized);
    assert!(message(error).contains("administrator"));
}

// ---- requests that were not asked for properly ---------------------------------------------

#[test]
fn an_action_that_was_not_asked_for_properly_sends_nothing() {
    let host = FakeHost::configured();
    // Jobs that must be confirmed first.
    for (action, target) in [
        (SCAN_DEEP, library_row()),
        (EMPTY_TRASH, library_row()),
        (SERIES_MARK_UNREAD, entry_target()),
        (CLEAR_QUEUE, ActionTarget::Source),
    ] {
        assert!(
            actions::run(&host, request(action, target, false)).is_err(),
            "{action}"
        );
    }
    // A row id, series id or book id that is not one token.
    for id in ["../x", "a/b", "", "a?deep=true"] {
        let row = ActionTarget::Row {
            page_id: "libraries".into(),
            row_id: id.into(),
            params: BTreeMap::new(),
        };
        assert!(
            actions::run(&host, request(SCAN, row, false)).is_err(),
            "{id:?}"
        );
        assert!(
            actions::run(
                &host,
                request(
                    SERIES_ANALYZE,
                    ActionTarget::Entry { entry: entry(id) },
                    false
                )
            )
            .is_err(),
            "{id:?}"
        );
        let chapter = ActionTarget::Chapter {
            entry: entry(SERIES),
            chapter: ChapterRef {
                key: id.into(),
                number: None,
            },
        };
        assert!(
            actions::run(&host, request(BOOK_ANALYZE, chapter, false)).is_err(),
            "{id:?}"
        );
    }
    // An action on a target it does not belong to, or of another kind of media.
    for (action, target) in [
        (SCAN, ActionTarget::Source),
        (SCAN, entry_target()),
        (CLEAR_QUEUE, library_row()),
        (SERIES_MARK_READ, library_row()),
        (BOOK_ANALYZE, entry_target()),
        (
            SERIES_ANALYZE,
            ActionTarget::Entry {
                entry: EntryRef {
                    kind: MediaKindWire::Anime,
                    key: SERIES.into(),
                },
            },
        ),
        (
            SCAN,
            ActionTarget::Row {
                page_id: "collections".into(),
                row_id: LIBRARY.into(),
                params: BTreeMap::new(),
            },
        ),
    ] {
        assert!(
            actions::run(&host, request(action, target, true)).is_err(),
            "{action}"
        );
    }
    // Inputs and a continuation belong to actions this plugin does not have.
    let mut with_input = request(SCAN, library_row(), false);
    with_input
        .inputs
        .insert("x".into(), InputValue::Toggle { value: true });
    assert!(actions::run(&host, with_input).is_err());
    let mut resumed = request(SCAN, library_row(), false);
    resumed.continuation = Some(
        serde_json::from_value(json!({
            "step": 1,
            "token": "token",
            "result": { "type": "confirmed" }
        }))
        .unwrap(),
    );
    assert!(actions::run(&host, resumed).is_err());
    let mut future = request(SCAN, library_row(), false);
    future.v = 2;
    assert!(actions::run(&host, future).is_err());

    let unknown = Error::from(
        actions::run(&host, request("library.delete", library_row(), true)).unwrap_err(),
    );
    assert_eq!(unknown.category(), ErrorCategory::Unsupported);
    assert!(host.requests().is_empty());
}

#[test]
fn an_unconfigured_plugin_reports_what_to_set_up_before_any_request() {
    let host = FakeHost::new();
    let error = Error::from(actions::run(&host, request(SCAN, library_row(), false)).unwrap_err());
    assert_eq!(error.category(), ErrorCategory::NeedsSetup);
    assert!(host.requests().is_empty());
}
