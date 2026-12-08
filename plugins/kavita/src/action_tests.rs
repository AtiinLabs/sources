//! Actions: what Ito offers for a series, a library and the server, and what running one does.

use std::collections::BTreeMap;

use ito_rs::actions::{
    ActionDescriptor, ActionInput, ActionOutcome, ActionRequest, ActionTarget, InputValue,
};
use ito_rs::error::ErrorCategory;
use ito_rs::sync::{ChapterRef, EntryRef, MediaKindWire};
use serde_json::{Value, json};

use crate::actions::{
    self, FORCE_SCAN, LIBRARY_FORCE_REFRESH_METADATA, SCAN, SERIES_ADD_TO_COLLECTION,
    SERIES_ADD_TO_READING_LIST, SERIES_ANALYZE, SERIES_MARK_READ, SERIES_MARK_UNREAD, SERIES_SCAN,
    SERIES_UNWANT, SERIES_WANT, SERVER_BACKUP, SERVER_CLEAR_CACHE,
};
use crate::host::Method;
use crate::testing::{BASE, FakeHost, fixtures, message};

const READING_LISTS_OWN: &str = "/api/ReadingList/lists?PageNumber=1&PageSize=100&includePromoted=false&sortByLastModified=false";
const OWN_LISTS: &str =
    r#"[{"id":2,"title":"Night Reads","itemCount":6,"ownerUserName":"reader"}]"#;

fn series_target(key: &str) -> ActionTarget {
    ActionTarget::Entry {
        entry: EntryRef {
            kind: MediaKindWire::Manga,
            key: key.to_owned(),
        },
    }
}

fn library_target(id: &str) -> ActionTarget {
    ActionTarget::Row {
        page_id: "libraries".to_owned(),
        row_id: id.to_owned(),
        params: BTreeMap::new(),
    }
}

fn request(target: ActionTarget, action: &str, confirmed: bool) -> ActionRequest {
    ActionRequest {
        v: 1,
        now_ms: 0,
        target,
        action_id: action.to_owned(),
        inputs: BTreeMap::new(),
        confirmed,
        invocation_id: None,
        continuation: None,
    }
}

fn choosing(mut request: ActionRequest, input: &str, value: &str) -> ActionRequest {
    request.inputs.insert(
        input.to_owned(),
        InputValue::Choice {
            value: value.to_owned(),
        },
    );
    request
}

fn ids(actions: &[ActionDescriptor]) -> Vec<&str> {
    actions.iter().map(|action| action.id.as_str()).collect()
}

fn enabled(actions: &[ActionDescriptor]) -> Vec<&str> {
    actions
        .iter()
        .filter(|action| action.enabled)
        .map(|action| action.id.as_str())
        .collect()
}

fn writes(host: &FakeHost) -> Vec<String> {
    host.calls()
        .into_iter()
        .filter(|c| c.starts_with("Post"))
        .collect()
}

fn series_with(pages_read: i64) -> String {
    let mut series: Value = serde_json::from_str(fixtures::SERIES_1).unwrap();
    series["pagesRead"] = json!(pages_read);
    series.to_string()
}

fn series_host(states: &[i64]) -> FakeHost {
    let bodies: Vec<String> = states.iter().map(|read| series_with(*read)).collect();
    let turns: Vec<(i32, &str)> = bodies.iter().map(|b| (200, b.as_str())).collect();
    FakeHost::configured()
        .respond_in_turn(Method::Get, &format!("{BASE}/api/Series/1"), &turns)
        .respond(
            Method::Post,
            &format!("{BASE}/api/Reader/mark-read"),
            200,
            "",
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/Reader/mark-unread"),
            200,
            "",
        )
}

fn entry_listing_host(account: &str, wanted: &str) -> FakeHost {
    FakeHost::configured()
        .json(Method::Get, "/api/Account", account)
        .json(
            Method::Get,
            "/api/Collection?ownedOnly=true",
            fixtures::COLLECTIONS_OWNED,
        )
        .json(Method::Post, READING_LISTS_OWN, OWN_LISTS)
        .json(Method::Get, "/api/want-to-read?seriesId=1", wanted)
}

// ---- listing ----------------------------------------------------------------------------------

#[test]
fn a_series_offers_read_state_want_to_read_lists_and_administrator_jobs() {
    let host = entry_listing_host(fixtures::ACCOUNT_READER, "false");
    let listed = actions::list(&host, &series_target("1")).unwrap();
    assert_eq!(
        ids(&listed),
        [
            "series.mark_read",
            "series.mark_unread",
            "series.want",
            "series.add_to_collection",
            "series.add_to_reading_list",
            "series.scan",
            "series.refresh_metadata",
            "series.analyze",
        ]
    );
    assert_eq!(
        enabled(&listed),
        [
            "series.mark_read",
            "series.mark_unread",
            "series.want",
            "series.add_to_collection",
            "series.add_to_reading_list"
        ]
    );
    let scan = listed.iter().find(|a| a.id == "series.scan").unwrap();
    assert_eq!(
        scan.disabled_reason.as_deref(),
        Some("Needs a Kavita administrator account.")
    );
}

#[test]
fn want_to_read_offers_the_opposite_of_what_kavita_holds() {
    let host = entry_listing_host(fixtures::ACCOUNT_READER, "true");
    let listed = actions::list(&host, &series_target("1")).unwrap();
    assert!(ids(&listed).contains(&"series.unwant"));
    assert!(!ids(&listed).contains(&"series.want"));
}

#[test]
fn the_list_actions_offer_the_users_own_collections_and_reading_lists_as_choices() {
    let host = entry_listing_host(fixtures::ACCOUNT_READER, "false");
    let listed = actions::list(&host, &series_target("1")).unwrap();
    let options = |id: &str| -> Vec<(String, String)> {
        let action = listed.iter().find(|a| a.id == id).unwrap();
        let [ActionInput::Choice { options, .. }] = action.inputs.as_slice() else {
            panic!("one choice expected");
        };
        options
            .iter()
            .map(|o| (o.value.clone(), o.label.clone()))
            .collect()
    };
    assert_eq!(
        options("series.add_to_collection"),
        [("6".to_owned(), "Favorites".to_owned())]
    );
    assert_eq!(
        options("series.add_to_reading_list"),
        [("2".to_owned(), "Night Reads".to_owned())]
    );
}

#[test]
fn a_read_only_account_cannot_change_lists_and_an_administrator_can_do_everything() {
    let host = entry_listing_host(fixtures::ACCOUNT_READ_ONLY, "false");
    let listed = actions::list(&host, &series_target("1")).unwrap();
    for id in ["series.add_to_collection", "series.add_to_reading_list"] {
        let action = listed.iter().find(|a| a.id == id).unwrap();
        assert!(!action.enabled && action.inputs.is_empty(), "{id}");
        assert_eq!(
            action.disabled_reason.as_deref(),
            Some("This Kavita account is read-only.")
        );
    }
    // Progress is the user's own and a read-only account may still change it.
    assert!(enabled(&listed).contains(&"series.mark_read"));

    let host = entry_listing_host(fixtures::ACCOUNT_ADMIN, "false");
    let listed = actions::list(&host, &series_target("1")).unwrap();
    assert_eq!(enabled(&listed).len(), listed.len());
}

#[test]
fn without_collections_or_lists_the_choice_actions_say_what_to_create() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(Method::Get, "/api/Collection?ownedOnly=true", "[]")
        .json(Method::Post, READING_LISTS_OWN, "[]")
        .json(Method::Get, "/api/want-to-read?seriesId=1", "false");
    let listed = actions::list(&host, &series_target("1")).unwrap();
    let action = listed
        .iter()
        .find(|a| a.id == "series.add_to_collection")
        .unwrap();
    assert!(!action.enabled);
    assert!(
        action
            .disabled_reason
            .as_deref()
            .unwrap()
            .contains("no Kavita collections")
    );
}

#[test]
fn library_rows_and_the_server_offer_jobs_only_to_administrators() {
    let reader = FakeHost::configured().json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER);
    let listed = actions::list(&reader, &library_target("1")).unwrap();
    assert_eq!(
        ids(&listed),
        [
            "library.scan",
            "library.force_scan",
            "library.refresh_metadata",
            "library.force_refresh_metadata"
        ]
    );
    assert!(enabled(&listed).is_empty());

    let admin = FakeHost::configured().json(Method::Get, "/api/Account", fixtures::ACCOUNT_ADMIN);
    assert_eq!(
        enabled(&actions::list(&admin, &library_target("1")).unwrap()).len(),
        4
    );
    let server = actions::list(&admin, &ActionTarget::Source).unwrap();
    assert_eq!(
        ids(&server),
        [
            "server.scan_all",
            "server.backup",
            "server.analyze_files",
            "server.clear_cache",
            "server.cleanup"
        ]
    );
    assert_eq!(enabled(&server).len(), 5);
}

#[test]
fn other_targets_offer_nothing_and_cost_no_request() {
    let host = FakeHost::configured();
    for target in [
        ActionTarget::Chapter {
            entry: EntryRef {
                kind: MediaKindWire::Manga,
                key: "1".to_owned(),
            },
            chapter: ChapterRef {
                key: "1".to_owned(),
                number: None,
            },
        },
        series_target("not-a-number"),
        ActionTarget::Page {
            page_id: "collections".to_owned(),
            params: BTreeMap::new(),
        },
    ] {
        assert!(actions::list(&host, &target).unwrap().is_empty());
    }
    assert!(host.requests().is_empty());
}

// ---- running: progress and lists --------------------------------------------------------------

#[test]
fn marking_a_series_read_asks_kavita_and_confirms_the_pages() {
    let host = series_host(&[2, 15]);
    let result = actions::run(&host, request(series_target("1"), SERIES_MARK_READ, false)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::Done);
    assert!(
        !result.effects.is_empty(),
        "the host is asked to pull progress back"
    );
    assert_eq!(writes(&host), ["Post /api/Reader/mark-read"]);
}

#[test]
fn marking_a_series_that_is_already_read_changes_nothing() {
    let host = series_host(&[15]);
    let result = actions::run(&host, request(series_target("1"), SERIES_MARK_READ, false)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::NoChange);
    assert!(writes(&host).is_empty());
}

#[test]
fn marking_a_series_read_that_kavita_does_not_complete_is_an_error() {
    let host = series_host(&[2, 2]);
    let error =
        actions::run(&host, request(series_target("1"), SERIES_MARK_READ, false)).unwrap_err();
    assert!(message(error).contains("did not confirm"));
}

/// The error an action reports and whether it says the change is unconfirmed.
fn unconfirmed(error: crate::error::Failure) -> bool {
    message(error).contains("did not confirm")
}

#[test]
fn a_read_back_that_fails_after_a_series_write_is_unconfirmed_not_unreachable() {
    for read in [(500, ""), (200, "not json")] {
        let first = series_with(2);
        let host = FakeHost::configured()
            .respond_in_turn(
                Method::Get,
                &format!("{BASE}/api/Series/1"),
                &[(200, &first), read],
            )
            .respond(
                Method::Post,
                &format!("{BASE}/api/Reader/mark-read"),
                200,
                "",
            );
        let error =
            actions::run(&host, request(series_target("1"), SERIES_MARK_READ, false)).unwrap_err();
        assert!(unconfirmed(error), "{read:?}");
        assert_eq!(writes(&host), ["Post /api/Reader/mark-read"]);

        let host = FakeHost::configured()
            .respond_in_turn(
                Method::Get,
                &format!("{BASE}/api/Series/1"),
                &[(200, &first), read],
            )
            .respond(
                Method::Post,
                &format!("{BASE}/api/Reader/mark-unread"),
                200,
                "",
            );
        let error =
            actions::run(&host, request(series_target("1"), SERIES_MARK_UNREAD, true)).unwrap_err();
        assert!(unconfirmed(error), "{read:?}");
    }
}

#[test]
fn a_read_back_that_fails_after_a_list_write_is_unconfirmed_not_unreachable() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Series/1", fixtures::SERIES_1)
        .respond_in_turn(
            Method::Get,
            &format!("{BASE}/api/want-to-read?seriesId=1"),
            &[(200, "false"), (500, "")],
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/want-to-read/add-series"),
            200,
            "",
        );
    let error = actions::run(&host, request(series_target("1"), SERIES_WANT, false)).unwrap_err();
    assert!(unconfirmed(error));

    // The collection's members read fine before the write and fail after it.
    let none = crate::testing::pagination(1, 500, 0, 1);
    let one = crate::testing::pagination(1, 500, 1, 1);
    let host = collection_host("[]").paged_in_turn(
        Method::Get,
        "/api/Series/series-by-collection?collectionId=6&PageNumber=1&PageSize=500",
        &[("[]", none), ("not json", one)],
    );
    let chosen = choosing(
        request(series_target("1"), SERIES_ADD_TO_COLLECTION, false),
        "collection",
        "6",
    );
    assert!(unconfirmed(actions::run(&host, chosen).unwrap_err()));
    assert_eq!(writes(&host), ["Post /api/Collection/update-for-series"]);

    let host = FakeHost::configured()
        .json(
            Method::Get,
            "/api/Series/5",
            r#"{"id":5,"name":"Delta Series","libraryId":1}"#,
        )
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(Method::Post, READING_LISTS_OWN, OWN_LISTS)
        .respond_in_turn(
            Method::Get,
            &format!("{BASE}/api/ReadingList/items?readingListId=2"),
            &[(200, r#"[{"id":1,"seriesId":2}]"#), (503, "")],
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/ReadingList/update-by-series"),
            200,
            "Updated",
        );
    let chosen = choosing(
        request(series_target("5"), SERIES_ADD_TO_READING_LIST, false),
        "reading_list",
        "2",
    );
    assert!(unconfirmed(actions::run(&host, chosen).unwrap_err()));
}

#[test]
fn marking_unread_needs_confirmation_and_resets_the_series() {
    let host = series_host(&[2, 0]);
    assert!(
        actions::run(
            &host,
            request(series_target("1"), SERIES_MARK_UNREAD, false)
        )
        .is_err()
    );
    assert!(host.requests().is_empty());

    let result =
        actions::run(&host, request(series_target("1"), SERIES_MARK_UNREAD, true)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::Done);

    let host = series_host(&[0]);
    let result =
        actions::run(&host, request(series_target("1"), SERIES_MARK_UNREAD, true)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::NoChange);
    assert!(writes(&host).is_empty());
}

#[test]
fn want_to_read_is_added_removed_and_read_back() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Series/1", fixtures::SERIES_1)
        .respond_in_turn(
            Method::Get,
            &format!("{BASE}/api/want-to-read?seriesId=1"),
            &[(200, "false"), (200, "true")],
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/want-to-read/add-series"),
            200,
            "",
        );
    let result = actions::run(&host, request(series_target("1"), SERIES_WANT, false)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::Done);

    let host = FakeHost::configured()
        .json(Method::Get, "/api/Series/1", fixtures::SERIES_1)
        .json(Method::Get, "/api/want-to-read?seriesId=1", "false");
    let result = actions::run(&host, request(series_target("1"), SERIES_UNWANT, false)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::NoChange);
}

fn collection_host(members: &str) -> FakeHost {
    FakeHost::configured()
        .json(Method::Get, "/api/Series/1", fixtures::SERIES_1)
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(
            Method::Get,
            "/api/Collection?ownedOnly=true",
            fixtures::COLLECTIONS_OWNED,
        )
        .paged_in_turn(
            Method::Get,
            "/api/Series/series-by-collection?collectionId=6&PageNumber=1&PageSize=500",
            &[(members, crate::testing::pagination(1, 500, 1, 1))],
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/Collection/update-for-series"),
            200,
            "",
        )
}

#[test]
fn a_series_joins_only_a_collection_the_user_owns() {
    let host = collection_host(r#"[{"id":1,"name":"Alpha Series"}]"#);
    let chosen = choosing(
        request(series_target("1"), SERIES_ADD_TO_COLLECTION, false),
        "collection",
        "6",
    );
    // Already a member in the first read: nothing is written.
    assert_eq!(
        actions::run(&host, chosen).unwrap().outcome,
        ActionOutcome::NoChange
    );
    assert!(writes(&host).is_empty());

    let other = choosing(
        request(series_target("1"), SERIES_ADD_TO_COLLECTION, false),
        "collection",
        "7",
    );
    assert_eq!(
        Error::from(actions::run(&host, other).unwrap_err()).category(),
        ErrorCategory::NotFound
    );
    assert!(writes(&host).is_empty());
}

use ito_rs::Error;

#[test]
fn adding_to_a_collection_writes_one_series_and_reads_it_back() {
    let host = FakeHost::configured()
        .json(
            Method::Get,
            "/api/Series/5",
            r#"{"id":5,"name":"Delta Series","libraryId":1}"#,
        )
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(
            Method::Get,
            "/api/Collection?ownedOnly=true",
            fixtures::COLLECTIONS_OWNED,
        )
        .paged_in_turn(
            Method::Get,
            "/api/Series/series-by-collection?collectionId=6&PageNumber=1&PageSize=500",
            &[
                (
                    r#"[{"id":1,"name":"Alpha Series"}]"#,
                    crate::testing::pagination(1, 500, 1, 1),
                ),
                (
                    r#"[{"id":1,"name":"Alpha Series"},{"id":5,"name":"Delta Series"}]"#,
                    crate::testing::pagination(1, 500, 2, 1),
                ),
            ],
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/Collection/update-for-series"),
            200,
            "",
        );
    let chosen = choosing(
        request(series_target("5"), SERIES_ADD_TO_COLLECTION, false),
        "collection",
        "6",
    );
    let result = actions::run(&host, chosen).unwrap();
    assert_eq!(result.outcome, ActionOutcome::Done);
    assert_eq!(writes(&host), ["Post /api/Collection/update-for-series"]);
}

#[test]
fn a_read_only_account_cannot_add_to_a_collection_even_if_asked() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Series/1", fixtures::SERIES_1)
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READ_ONLY);
    let chosen = choosing(
        request(series_target("1"), SERIES_ADD_TO_COLLECTION, false),
        "collection",
        "6",
    );
    assert_eq!(
        message(actions::run(&host, chosen).unwrap_err()),
        "This Kavita account is read-only."
    );
    assert!(writes(&host).is_empty());
}

#[test]
fn a_series_is_added_to_a_reading_list_once() {
    let host = FakeHost::configured()
        .json(
            Method::Get,
            "/api/Series/5",
            r#"{"id":5,"name":"Delta Series","libraryId":1}"#,
        )
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(Method::Post, READING_LISTS_OWN, OWN_LISTS)
        .respond_in_turn(
            Method::Get,
            &format!("{BASE}/api/ReadingList/items?readingListId=2"),
            &[
                (200, r#"[{"id":1,"seriesId":2}]"#),
                (200, r#"[{"id":1,"seriesId":2},{"id":2,"seriesId":5}]"#),
            ],
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/ReadingList/update-by-series"),
            200,
            "Updated",
        );
    let chosen = choosing(
        request(series_target("5"), SERIES_ADD_TO_READING_LIST, false),
        "reading_list",
        "2",
    );
    assert_eq!(
        actions::run(&host, chosen).unwrap().outcome,
        ActionOutcome::Done
    );

    // The reading list that already holds the series is left alone.
    let host = FakeHost::configured()
        .json(
            Method::Get,
            "/api/Series/5",
            r#"{"id":5,"name":"Delta Series","libraryId":1}"#,
        )
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(Method::Post, READING_LISTS_OWN, OWN_LISTS)
        .json(
            Method::Get,
            "/api/ReadingList/items?readingListId=2",
            fixtures::READING_LIST_ITEMS,
        );
    let chosen = choosing(
        request(series_target("5"), SERIES_ADD_TO_READING_LIST, false),
        "reading_list",
        "2",
    );
    assert_eq!(
        actions::run(&host, chosen).unwrap().outcome,
        ActionOutcome::NoChange
    );
    assert!(
        !host
            .calls()
            .iter()
            .any(|call| call.contains("update-by-series"))
    );
}

// ---- running: jobs ----------------------------------------------------------------------------

#[test]
fn a_library_job_is_started_never_finished_and_checks_the_library_exists() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Library/libraries", fixtures::LIBRARIES)
        .respond(
            Method::Post,
            &format!("{BASE}/api/Library/scan?libraryId=1&force=false"),
            200,
            "",
        );
    let result = actions::run(&host, request(library_target("1"), SCAN, false)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::Started);
    assert!(result.message.unwrap().contains("runs on the server"));

    // Kavita answers 200 for a library that is not there, so this one is never queued.
    let missing = actions::run(&host, request(library_target("99"), SCAN, false)).unwrap_err();
    assert_eq!(Error::from(missing).category(), ErrorCategory::NotFound);
    assert_eq!(writes(&host).len(), 1);
}

#[test]
fn forced_jobs_use_their_own_endpoint_and_need_confirmation() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Library/libraries", fixtures::LIBRARIES)
        .respond(
            Method::Post,
            &format!("{BASE}/api/Library/scan?libraryId=1&force=true"),
            200,
            "",
        )
        .respond(
            Method::Post,
            &format!(
                "{BASE}/api/Library/refresh-metadata?libraryId=1&force=true&forceColorscape=false"
            ),
            200,
            "",
        );
    assert!(actions::run(&host, request(library_target("1"), FORCE_SCAN, false)).is_err());
    assert!(
        actions::run(
            &host,
            request(library_target("1"), LIBRARY_FORCE_REFRESH_METADATA, false)
        )
        .is_err()
    );
    assert!(host.requests().is_empty());
    for action in [FORCE_SCAN, LIBRARY_FORCE_REFRESH_METADATA] {
        let result = actions::run(&host, request(library_target("1"), action, true)).unwrap();
        assert_eq!(result.outcome, ActionOutcome::Started);
    }
}

#[test]
fn a_series_job_reads_the_series_first_and_sends_its_library() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Series/1", fixtures::SERIES_1)
        .respond(Method::Post, &format!("{BASE}/api/Series/analyze"), 200, "");
    let result = actions::run(&host, request(series_target("1"), SERIES_ANALYZE, false)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::Started);
    let body: Value = serde_json::from_slice(host.requests()[1].body.as_deref().unwrap()).unwrap();
    assert_eq!(body["libraryId"], 1);
    assert_eq!(body["seriesId"], 1);
}

#[test]
fn a_non_administrator_is_told_the_job_needs_one() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Series/1", fixtures::SERIES_1)
        .respond(Method::Post, &format!("{BASE}/api/Series/scan"), 403, "");
    let error = actions::run(&host, request(series_target("1"), SERIES_SCAN, false)).unwrap_err();
    assert_eq!(message(error), crate::error::ADMIN_REQUIRED);
}

#[test]
fn server_jobs_run_from_the_source_and_the_server_page() {
    let host = FakeHost::configured()
        .respond(
            Method::Post,
            &format!("{BASE}/api/Server/backup-db"),
            200,
            "",
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/Server/clear-cache"),
            200,
            "",
        );
    let result = actions::run(&host, request(ActionTarget::Source, SERVER_BACKUP, false)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::Started);

    let page = ActionTarget::Page {
        page_id: "server".to_owned(),
        params: BTreeMap::new(),
    };
    assert!(actions::run(&host, request(page.clone(), SERVER_CLEAR_CACHE, false)).is_err());
    assert_eq!(
        actions::run(&host, request(page, SERVER_CLEAR_CACHE, true))
            .unwrap()
            .outcome,
        ActionOutcome::Started
    );
}

// ---- running: refusals ------------------------------------------------------------------------

#[test]
fn malformed_requests_do_nothing() {
    let host = FakeHost::configured();
    let mut stale = request(series_target("1"), SERIES_MARK_READ, false);
    stale.v = 2;
    let with_input = choosing(
        request(series_target("1"), SERIES_MARK_READ, false),
        "x",
        "1",
    );
    let two_inputs = choosing(
        choosing(
            request(series_target("1"), SERIES_ADD_TO_COLLECTION, false),
            "collection",
            "6",
        ),
        "extra",
        "1",
    );
    let not_a_choice = {
        let mut r = request(series_target("1"), SERIES_ADD_TO_COLLECTION, false);
        r.inputs.insert(
            "collection".to_owned(),
            InputValue::Text {
                value: "6".to_owned(),
            },
        );
        r
    };
    let anime = request(
        ActionTarget::Entry {
            entry: EntryRef {
                kind: MediaKindWire::Anime,
                key: "1".to_owned(),
            },
        },
        SERIES_MARK_READ,
        false,
    );
    for bad in [
        stale,
        with_input,
        two_inputs,
        not_a_choice,
        anime,
        request(series_target("1"), SERIES_ADD_TO_COLLECTION, false),
        request(series_target("../1"), SERIES_MARK_READ, false),
        request(library_target("abc"), SCAN, false),
        // A library action aimed at a series, a series action aimed at the server.
        request(series_target("1"), SCAN, false),
        request(ActionTarget::Source, SERIES_SCAN, false),
    ] {
        assert!(actions::run(&host, bad).is_err());
    }
    let unknown = actions::run(
        &host,
        request(ActionTarget::Source, "server.format_disk", true),
    )
    .expect_err("an undeclared action is not run");
    assert!(matches!(Error::from(unknown), Error::Unsupported));
    assert!(host.requests().is_empty());
}
