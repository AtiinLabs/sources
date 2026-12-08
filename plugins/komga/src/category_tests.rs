//! Categories as Komga collections, and the entry stubs a pull carries.
//!
//! Komga's collection update replaces the whole member list: observed on a disposable Komga
//! 1.30.2, `PATCH {"seriesIds":[B]}` on a collection holding `[A]` leaves `[B]`, an empty list is
//! refused with 400, a duplicate with 400, and a collection a user can only partly see comes
//! back `filtered` with the hidden members left out. The tests pin what the plugin does with
//! that: it re-reads before it writes, appends or removes one series, and never rewrites or
//! empties what it can't see in full.

use ito_rs::Error;
use ito_rs::error::ErrorCategory;
use ito_rs::sync::EntryRef;
use ito_rs::sync::{
    CategoryModel, ErrorCategoryWire, EventCategory, EventOutcome, MediaKindWire, PullScope,
    RemoteStatus, SyncCategoriesResponse, SyncEvent, SyncEventEnvelope, SyncEventResult,
    SyncPullRequest, SyncPullResponse, SyncPushRequest, SyncTopic,
};
use ito_rs::wire::Envelope;
use serde_json::{Value, json};

use crate::api::Client;
use crate::error::Failure;
use crate::host::{HttpRequest, Method};
use crate::sync;
use crate::testing::{BASE, FakeHost, fixtures, message};

const ALPHA: &str = "0SFCWF84P4DHY";
const BETA: &str = "0SFCWF85244YR";
const GAMMA: &str = "0SFCWF8564EJ5";
const FAVORITES: &str = "0SFCZQVJA4D1P";
const WEEKEND: &str = "0SFCZQVVP4EHN";
const MIXED: &str = "0SFCZSRXP4BXJ";

fn url(path: &str) -> String {
    format!("{BASE}{path}")
}

fn collection_url(id: &str) -> String {
    url(&format!("/api/v1/collections/{id}"))
}

fn list_url() -> String {
    url("/api/v1/collections?unpaged=true")
}

fn series_url(id: &str) -> String {
    url(&format!("/api/v1/series/{id}"))
}

fn entry(key: &str) -> EntryRef {
    EntryRef {
        kind: MediaKindWire::Manga,
        key: key.into(),
    }
}

/// A collection as Komga sends it.
fn collection(id: &str, name: &str, members: &[&str], filtered: bool) -> Value {
    json!({
        "id": id,
        "name": name,
        "ordered": false,
        "seriesIds": members,
        "createdDate": "2026-12-08T09:04:41Z",
        "lastModifiedDate": "2026-12-08T09:04:41Z",
        "filtered": filtered,
    })
}

/// An unpaged listing of collections, as `GET /api/v1/collections?unpaged=true` answers.
fn listing(collections: &[Value]) -> String {
    let mut page: Value = serde_json::from_str(fixtures::COLLECTIONS).unwrap();
    page["content"] = json!(collections);
    page["totalElements"] = json!(collections.len());
    page["last"] = json!(true);
    page.to_string()
}

/// A series as Komga sends it, with the given id and progress counts.
fn series(id: &str, read: i64, in_progress: i64, unread: i64) -> String {
    let list: Value = serde_json::from_str(fixtures::PLATFORM_SERIES_LIST).unwrap();
    let mut series = list["content"][0].clone();
    series["id"] = json!(id);
    series["booksCount"] = json!(read + in_progress + unread);
    series["booksReadCount"] = json!(read);
    series["booksInProgressCount"] = json!(in_progress);
    series["booksUnreadCount"] = json!(unread);
    series.to_string()
}

fn favorites() -> Value {
    collection(FAVORITES, "Favorites", &[ALPHA, GAMMA], false)
}

fn weekend() -> Value {
    collection(WEEKEND, "Weekend", &[BETA], false)
}

// ---- pull -----------------------------------------------------------------------------------

fn pull_request(scope: PullScope, key: Option<&str>, topics: &[SyncTopic]) -> SyncPullRequest {
    SyncPullRequest {
        v: 1,
        now_ms: 1,
        scope,
        entry: key.map(entry),
        topics: topics.to_vec(),
        cursor: None,
        limit: 200,
        watermark: None,
    }
}

fn pull(host: &FakeHost, request: &SyncPullRequest) -> SyncPullResponse {
    let response = sync::pull(host, request).unwrap();
    response.validate().expect("the SDK accepts the response");
    response
}

#[test]
fn an_entry_pull_reports_the_collections_a_series_belongs_to() {
    let host = FakeHost::configured()
        .respond(Method::Get, &series_url(ALPHA), 200, series(ALPHA, 0, 0, 3))
        .respond(
            Method::Get,
            &list_url(),
            200,
            listing(&[favorites(), weekend()]),
        );
    let request = pull_request(PullScope::Entry, Some(ALPHA), &[SyncTopic::Categories]);
    let response = pull(&host, &request);
    let state = &response.entries[0];
    assert_eq!(
        state.category_ids.as_deref(),
        Some(&[FAVORITES.to_owned()][..])
    );
    // Chapters were not asked for, so they are unknown rather than none: no books were read.
    assert!(state.chapters.is_empty() && !state.chapters_complete);
    assert_eq!(state.in_library, None);
    let names: Vec<(&str, &str)> = response
        .categories
        .as_ref()
        .unwrap()
        .iter()
        .map(|c| (c.id.as_str(), c.name.as_str()))
        .collect();
    assert_eq!(names, [(FAVORITES, "Favorites"), (WEEKEND, "Weekend")]);
    assert_eq!(host.requests().len(), 2);
}

#[test]
fn a_series_in_no_collection_has_an_empty_category_list_not_an_unknown_one() {
    let host = FakeHost::configured()
        .respond(Method::Get, &series_url(ALPHA), 200, series(ALPHA, 0, 0, 3))
        .respond(Method::Get, &list_url(), 200, listing(&[weekend()]));
    let request = pull_request(PullScope::Entry, Some(ALPHA), &[SyncTopic::Categories]);
    let state = &pull(&host, &request).entries[0];
    assert_eq!(state.category_ids, Some(Vec::new()));
}

#[test]
fn categories_are_only_read_when_asked_for() {
    // No collection listing is scripted: asking for one would fail the test.
    let host = FakeHost::configured()
        .respond(Method::Get, &series_url(ALPHA), 200, series(ALPHA, 0, 0, 3))
        .respond(
            Method::Post,
            "https://komga.test/api/v1/books/list?page=0&size=500&sort=metadata.numberSort,asc&sort=url,asc",
            200,
            fixtures::PLATFORM_BOOKS_ALPHA,
        );
    let request = pull_request(PullScope::Entry, Some(ALPHA), &[SyncTopic::ReadState]);
    let response = pull(&host, &request);
    assert_eq!(response.categories, None);
    assert_eq!(response.entries[0].category_ids, None);
    assert!(response.entries[0].chapters_complete);
}

#[test]
fn a_library_pull_reports_every_series_with_its_collections() {
    let series_page = {
        let mut page: Value = serde_json::from_str(fixtures::PLATFORM_SERIES_LIST).unwrap();
        for (index, id) in [ALPHA, BETA, GAMMA].into_iter().enumerate() {
            page["content"][index]["id"] = json!(id);
        }
        page["content"][2]["deleted"] = json!(true);
        page.to_string()
    };
    let host = FakeHost::configured()
        .respond(
            Method::Post,
            "https://komga.test/api/v1/series/list?page=0&size=100&sort=metadata.titleSort,asc&sort=created,asc",
            200,
            series_page,
        )
        .respond(Method::Get, &list_url(), 200, listing(&[favorites(), weekend()]));
    let request = pull_request(PullScope::Library, None, &[SyncTopic::Categories]);
    let response = pull(&host, &request);
    let by_series: Vec<(&str, Option<&[String]>)> = response
        .entries
        .iter()
        .map(|e| (e.entry.key.as_str(), e.category_ids.as_deref()))
        .collect();
    // Gamma is in Komga's trash, so it is not reported; Beta is in one collection, Alpha in one.
    assert_eq!(
        by_series,
        [
            (ALPHA, Some(&[FAVORITES.to_owned()][..])),
            (BETA, Some(&[WEEKEND.to_owned()][..]))
        ]
    );
    assert!(response.entries.iter().all(|e| !e.chapters_complete));
    assert_eq!(response.categories.as_ref().unwrap().len(), 2);
}

#[test]
fn a_library_pull_with_categories_and_chapters_reads_books_only_for_series_with_progress() {
    let series_page = {
        let mut page: Value = serde_json::from_str(fixtures::PLATFORM_SERIES_LIST).unwrap();
        for (index, id) in [ALPHA, BETA, GAMMA].into_iter().enumerate() {
            page["content"][index]["id"] = json!(id);
        }
        page.to_string()
    };
    // Gamma has no progress, so its books are not scripted and a request for them would fail.
    let books = |series: &str| {
        let mut books: Value = serde_json::from_str(fixtures::PLATFORM_BOOKS_ALPHA).unwrap();
        for book in books["content"].as_array_mut().unwrap() {
            book["seriesId"] = json!(series);
        }
        books.to_string()
    };
    let books_url = "https://komga.test/api/v1/books/list?page=0&size=500&sort=metadata.numberSort,asc&sort=url,asc";
    let host = FakeHost::configured()
        .respond(
            Method::Post,
            "https://komga.test/api/v1/series/list?page=0&size=20&sort=metadata.titleSort,asc&sort=created,asc",
            200,
            series_page,
        )
        .respond(Method::Get, &list_url(), 200, listing(&[favorites()]))
        .respond_to_body(Method::Post, books_url, ALPHA, 200, books(ALPHA))
        .respond_to_body(Method::Post, books_url, BETA, 200, books(BETA));
    let request = pull_request(
        PullScope::Library,
        None,
        &[SyncTopic::Categories, SyncTopic::ReadState],
    );
    let response = pull(&host, &request);
    let shape: Vec<(&str, bool, usize)> = response
        .entries
        .iter()
        .map(|e| (e.entry.key.as_str(), e.chapters_complete, e.chapters.len()))
        .collect();
    assert_eq!(
        shape,
        [(ALPHA, true, 3), (BETA, true, 3), (GAMMA, false, 0)]
    );
    // Gamma has no progress but is in Favorites, so its collections are still reported.
    assert_eq!(
        response.entries[2].category_ids,
        Some(vec![FAVORITES.to_owned()])
    );
}

#[test]
fn collections_are_the_remote_categories_with_komgas_own_ids() {
    let host = FakeHost::configured().respond(Method::Get, &list_url(), 200, fixtures::COLLECTIONS);
    let categories = sync::categories(&Client::connect(&host).unwrap()).unwrap();
    let wire = SyncCategoriesResponse {
        v: 1,
        categories: categories.clone(),
    };
    wire.validate().unwrap();
    let pairs: Vec<(&str, &str)> = categories
        .iter()
        .map(|c| (c.id.as_str(), c.name.as_str()))
        .collect();
    assert_eq!(pairs, [(FAVORITES, "Favorites"), (WEEKEND, "Weekend")]);
    assert_eq!(sync::info().categories, CategoryModel::Remote);
}

#[test]
fn a_collection_listing_that_may_be_partial_is_an_error_not_fewer_categories() {
    // Komga says more is coming, or fewer collections arrived than it counted.
    for edit in [
        |page: &mut Value| page["last"] = json!(false),
        |page: &mut Value| page["totalElements"] = json!(5),
    ] {
        let mut page: Value = serde_json::from_str(fixtures::COLLECTIONS).unwrap();
        edit(&mut page);
        let host = FakeHost::configured().respond(Method::Get, &list_url(), 200, page.to_string());
        assert!(sync::categories(&Client::connect(&host).unwrap()).is_err());
    }
}

#[test]
fn more_collections_than_the_wire_allows_are_refused() {
    let many: Vec<Value> = (0..257)
        .map(|n| {
            collection(
                &format!("C{n}"),
                &format!("Collection {n}"),
                &[ALPHA],
                false,
            )
        })
        .collect();
    let host = FakeHost::configured().respond(Method::Get, &list_url(), 200, listing(&many));
    let failure = sync::categories(&Client::connect(&host).unwrap()).unwrap_err();
    assert!(matches!(
        failure,
        Failure::Refused {
            code: "categories.too_many",
            ..
        }
    ));
}

// ---- stubs ----------------------------------------------------------------------------------

#[test]
fn an_entry_stub_carries_the_title_cover_and_status_komga_already_sent() {
    let list: Value = serde_json::from_str(fixtures::PLATFORM_SERIES_LIST).unwrap();
    for (status, title, name, expected, shown) in [
        (
            "ONGOING",
            "Night Harbor",
            "night-harbor",
            RemoteStatus::Ongoing,
            "Night Harbor",
        ),
        (
            "ENDED",
            "",
            "Paper Lanterns",
            RemoteStatus::Completed,
            "Paper Lanterns",
        ),
        ("ABANDONED", "  ", "", RemoteStatus::Cancelled, ALPHA),
        (
            "HIATUS",
            "Glass Orchard",
            "x",
            RemoteStatus::Hiatus,
            "Glass Orchard",
        ),
        ("", "Plain", "x", RemoteStatus::Unknown, "Plain"),
    ] {
        let mut body = list["content"][0].clone();
        body["id"] = json!(ALPHA);
        body["name"] = json!(name);
        body["metadata"]["title"] = json!(title);
        body["metadata"]["status"] = json!(status);
        let host =
            FakeHost::configured().respond(Method::Get, &series_url(ALPHA), 200, body.to_string());
        // No topic asked for: the stub is all that comes back.
        let request = pull_request(PullScope::Entry, Some(ALPHA), &[]);
        let response = pull(&host, &request);
        let stub = response.entries[0].stub.as_ref().expect("a stub");
        assert_eq!(stub.title, shown, "{status}");
        assert_eq!(stub.status, expected, "{status}");
        assert_eq!(
            stub.cover.as_deref(),
            Some(format!("ito://com.atiinlabs.komga/api/v1/series/{ALPHA}/thumbnail").as_str())
        );
    }
}

// ---- push -----------------------------------------------------------------------------------

fn changed(desired: &[&str], managed: Option<&[&str]>) -> SyncEvent {
    SyncEvent::CategoriesChanged {
        categories: desired
            .iter()
            .map(|id| EventCategory {
                ito_name: format!("Category {id}"),
                remote_id: Some((*id).to_owned()),
            })
            .collect(),
        managed_remote_ids: managed.map(|ids| ids.iter().map(|id| (*id).to_owned()).collect()),
    }
}

fn request_for(key: &str, events: Vec<SyncEvent>) -> SyncPushRequest {
    SyncPushRequest {
        v: 1,
        now_ms: 1,
        entry: entry(key),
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

fn push_events(host: &FakeHost, key: &str, events: Vec<SyncEvent>) -> Vec<SyncEventResult> {
    let request = request_for(key, events);
    request.validate().expect("the SDK accepts the request");
    let response = sync::push(host, &request).unwrap();
    response.validate().expect("the SDK accepts the response");
    response.results
}

fn push_one(host: &FakeHost, key: &str, event: SyncEvent) -> SyncEventResult {
    let mut results = push_events(host, key, vec![event]);
    assert_eq!(results.len(), 1);
    results.remove(0)
}

/// A server where `key` exists, the given collections exist and the account is `account`.
fn server(key: &str, collections: &[Value], account: &str) -> FakeHost {
    FakeHost::configured()
        .respond(Method::Get, &series_url(key), 200, series(key, 0, 0, 3))
        .respond(Method::Get, &list_url(), 200, listing(collections))
        .json(Method::Get, "/api/v2/users/me", account)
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

fn refused(result: &SyncEventResult, code: &str) {
    assert_eq!(result.outcome, EventOutcome::Error, "{code}");
    assert_eq!(result.code.as_deref(), Some(code));
}

#[test]
fn adding_a_series_appends_it_to_the_collection_and_checks_the_result() {
    // Beta joins Favorites. The collection is re-read, replaced with itself plus Beta, and read
    // again to confirm.
    let before = favorites();
    let after = collection(FAVORITES, "Favorites", &[ALPHA, GAMMA, BETA], false);
    let host = server(BETA, &[favorites(), weekend()], fixtures::USER_ADMIN)
        .respond_in_turn(
            Method::Get,
            &collection_url(FAVORITES),
            &[(200, &before.to_string()), (200, &after.to_string())],
        )
        .respond(Method::Patch, &collection_url(FAVORITES), 204, []);
    let result = push_one(
        &host,
        BETA,
        changed(&[FAVORITES, WEEKEND], Some(&[FAVORITES, WEEKEND])),
    );
    assert_eq!(result.outcome, EventOutcome::Ok, "{result:?}");
    let sent = writes(&host);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, Method::Patch);
    assert_eq!(sent[0].url, collection_url(FAVORITES));
    // Existing members keep their order and Beta goes last.
    assert_eq!(body(&sent[0]), json!({ "seriesIds": [ALPHA, GAMMA, BETA] }));
    // Weekend already held Beta, so it was never rewritten.
    assert!(
        !host
            .requests()
            .iter()
            .any(|request| request.url == collection_url(WEEKEND))
    );
}

#[test]
fn removing_a_series_sends_the_other_members_and_never_empties_a_collection() {
    let before = favorites();
    let after = collection(FAVORITES, "Favorites", &[GAMMA], false);
    let host = server(ALPHA, &[favorites(), weekend()], fixtures::USER_ADMIN)
        .respond_in_turn(
            Method::Get,
            &collection_url(FAVORITES),
            &[(200, &before.to_string()), (200, &after.to_string())],
        )
        .respond(Method::Patch, &collection_url(FAVORITES), 204, []);
    let result = push_one(&host, ALPHA, changed(&[], Some(&[FAVORITES])));
    assert_eq!(result.outcome, EventOutcome::Ok, "{result:?}");
    assert_eq!(body(&writes(&host)[0]), json!({ "seriesIds": [GAMMA] }));

    // Weekend holds only Beta, and Komga refuses an empty collection: nothing is written.
    let host = server(BETA, &[favorites(), weekend()], fixtures::USER_ADMIN);
    let result = push_one(&host, BETA, changed(&[], Some(&[WEEKEND])));
    refused(&result, "collection.would_be_empty");
    assert!(writes(&host).is_empty());
}

#[test]
fn a_collection_ito_does_not_manage_is_never_changed() {
    // Alpha is in Favorites. Ito manages only Weekend and wants nothing, or manages nothing.
    for managed in [Some(&[WEEKEND][..]), Some(&[][..]), None] {
        let host = server(ALPHA, &[favorites(), weekend()], fixtures::USER_ADMIN);
        let result = push_one(&host, ALPHA, changed(&[], managed));
        assert_eq!(result.outcome, EventOutcome::AlreadyApplied, "{managed:?}");
        assert!(writes(&host).is_empty(), "{managed:?}");
    }
}

#[test]
fn a_series_that_is_already_where_ito_wants_it_costs_no_write_and_no_role_check() {
    // No account is scripted: reading the role for a no-op would fail the test.
    let host = FakeHost::configured()
        .respond(Method::Get, &series_url(ALPHA), 200, series(ALPHA, 0, 0, 3))
        .respond(
            Method::Get,
            &list_url(),
            200,
            listing(&[favorites(), weekend()]),
        );
    let result = push_one(
        &host,
        ALPHA,
        changed(&[FAVORITES], Some(&[FAVORITES, WEEKEND])),
    );
    assert_eq!(result.outcome, EventOutcome::AlreadyApplied);
    assert!(writes(&host).is_empty());

    // A category Ito has not mapped to a collection has nothing to do on Komga.
    let unmapped = SyncEvent::CategoriesChanged {
        categories: vec![EventCategory {
            ito_name: "Local only".into(),
            remote_id: None,
        }],
        managed_remote_ids: Some(Vec::new()),
    };
    assert_eq!(
        push_one(&host, ALPHA, unmapped).outcome,
        EventOutcome::AlreadyApplied
    );
}

#[test]
fn changing_collections_needs_an_administrator_and_says_so() {
    let host = server(BETA, &[favorites(), weekend()], fixtures::USER_STANDARD);
    let result = push_one(&host, BETA, changed(&[FAVORITES], Some(&[FAVORITES])));
    refused(&result, "account.not_admin");
    assert!(writes(&host).is_empty());

    // Where the server can't name the role, its own 403 decides and is reported as a rejection.
    let host = FakeHost::configured()
        .respond(Method::Get, &series_url(BETA), 200, series(BETA, 0, 0, 3))
        .respond(
            Method::Get,
            &list_url(),
            200,
            listing(&[favorites(), weekend()]),
        )
        .respond(Method::Get, &url("/api/v2/users/me"), 404, "")
        .respond(
            Method::Get,
            &collection_url(FAVORITES),
            200,
            favorites().to_string(),
        )
        .respond(
            Method::Patch,
            &collection_url(FAVORITES),
            403,
            "private-content",
        );
    let result = push_one(&host, BETA, changed(&[FAVORITES], Some(&[FAVORITES])));
    assert_eq!(result.outcome, EventOutcome::Error);
    assert_eq!(result.category, Some(ErrorCategoryWire::Unauthorized));
    assert_eq!(result.code.as_deref(), Some("remote.rejected"));
}

#[test]
fn a_collection_the_account_only_partly_sees_is_never_rewritten() {
    // Restricted accounts get `filtered` and only the members they may see; replacing the list
    // with it would delete the rest.
    let filtered = collection(MIXED, "Mixed", &[ALPHA], true);
    for (key, desired, managed) in [
        (GAMMA, vec![MIXED], vec![MIXED]),
        (ALPHA, vec![], vec![MIXED]),
    ] {
        let host = server(key, std::slice::from_ref(&filtered), fixtures::USER_ADMIN);
        let result = push_one(&host, key, changed(&desired, Some(&managed)));
        refused(&result, "collection.partly_hidden");
        assert!(writes(&host).is_empty());
    }

    // The same collection, as Komga really answered a user who may not see one series.
    let listing = fixtures::COLLECTIONS_RESTRICTED;
    let page: Value = serde_json::from_str(listing).unwrap();
    assert_eq!(page["content"][1]["filtered"], json!(true));
}

#[test]
fn a_change_that_cannot_be_applied_is_refused_before_any_write() {
    // Two changes, the second impossible: the first is not written either.
    let host = server(BETA, &[favorites(), weekend()], fixtures::USER_ADMIN);
    let result = push_one(
        &host,
        BETA,
        changed(&[FAVORITES], Some(&[FAVORITES, WEEKEND])),
    );
    refused(&result, "collection.would_be_empty");
    assert!(writes(&host).is_empty());

    // A collection that doesn't exist, or that Ito doesn't manage.
    let host = server(BETA, &[favorites()], fixtures::USER_ADMIN);
    refused(
        &push_one(&host, BETA, changed(&["GONE"], Some(&["GONE"]))),
        "category.unknown",
    );
    // The SDK never sends this: it refuses a desired category outside the managed ones. The
    // plugin refuses it too, rather than trust that.
    let results = sync::push(
        &host,
        &request_for(BETA, vec![changed(&[FAVORITES], Some(&[WEEKEND]))]),
    )
    .unwrap()
    .results;
    refused(&results[0], "category.unmanaged");
    assert!(writes(&host).is_empty());
}

#[test]
fn the_member_list_sent_comes_from_a_read_made_just_before_the_write() {
    // Someone added Gamma to Weekend after the listing was read. Replacing from the listing
    // would delete Gamma; the fresh read keeps it.
    let listed = weekend();
    let fresh = collection(WEEKEND, "Weekend", &[BETA, GAMMA], false);
    let after = collection(WEEKEND, "Weekend", &[BETA, GAMMA, ALPHA], false);
    let host = server(ALPHA, &[favorites(), listed], fixtures::USER_ADMIN)
        .respond_in_turn(
            Method::Get,
            &collection_url(WEEKEND),
            &[(200, &fresh.to_string()), (200, &after.to_string())],
        )
        .respond(Method::Patch, &collection_url(WEEKEND), 204, []);
    let result = push_one(
        &host,
        ALPHA,
        changed(&[FAVORITES, WEEKEND], Some(&[FAVORITES, WEEKEND])),
    );
    assert_eq!(result.outcome, EventOutcome::Ok, "{result:?}");
    assert_eq!(
        body(&writes(&host)[0]),
        json!({ "seriesIds": [BETA, GAMMA, ALPHA] })
    );

    // If the fresh read shows the change already there, nothing is written.
    let fresh = collection(WEEKEND, "Weekend", &[BETA, ALPHA], false);
    let host = server(ALPHA, &[favorites(), weekend()], fixtures::USER_ADMIN).respond(
        Method::Get,
        &collection_url(WEEKEND),
        200,
        fresh.to_string(),
    );
    let result = push_one(
        &host,
        ALPHA,
        changed(&[FAVORITES, WEEKEND], Some(&[FAVORITES, WEEKEND])),
    );
    assert_eq!(result.outcome, EventOutcome::AlreadyApplied);
    assert!(writes(&host).is_empty());
}

#[test]
fn a_204_alone_is_not_an_acknowledgment_when_komga_does_not_show_the_change() {
    // The collection reads the same before and after: whatever the 204 meant, it didn't apply.
    let host = server(BETA, &[favorites(), weekend()], fixtures::USER_ADMIN)
        .respond(
            Method::Get,
            &collection_url(FAVORITES),
            200,
            favorites().to_string(),
        )
        .respond(Method::Patch, &collection_url(FAVORITES), 204, []);
    let result = push_one(&host, BETA, changed(&[FAVORITES], Some(&[FAVORITES])));
    assert_eq!(result.outcome, EventOutcome::Error);
    assert_eq!(result.code.as_deref(), Some("remote.not_acknowledged"));

    // Neither is a gateway's 200.
    let host = server(BETA, &[favorites(), weekend()], fixtures::USER_ADMIN)
        .respond(
            Method::Get,
            &collection_url(FAVORITES),
            200,
            favorites().to_string(),
        )
        .respond(
            Method::Patch,
            &collection_url(FAVORITES),
            200,
            "<html>sign in</html>",
        );
    let result = push_one(&host, BETA, changed(&[FAVORITES], Some(&[FAVORITES])));
    assert_eq!(result.outcome, EventOutcome::Error);
}

#[test]
fn a_read_back_that_fails_after_an_acknowledged_write_is_an_unconfirmed_change() {
    // Komga answered 204, so the write may well have applied. Whatever stops the read that
    // checks it must not be reported as the server being unreachable, rejecting or broken.
    let before = favorites().to_string();
    let after = collection(FAVORITES, "Favorites", &[ALPHA, GAMMA, BETA], false).to_string();
    let read_backs: [(i32, &str); 5] = [
        (500, "private-content"),
        (401, "private-content"),
        (404, "private-content"),
        (200, "<html>private-content</html>"),
        (200, "{\"id\":"),
    ];
    for (status, body) in read_backs {
        let host = server(BETA, &[favorites(), weekend()], fixtures::USER_ADMIN)
            .respond_in_turn(
                Method::Get,
                &collection_url(FAVORITES),
                &[(200, &before), (status, body)],
            )
            .respond(Method::Patch, &collection_url(FAVORITES), 204, []);
        let results = push_events(
            &host,
            BETA,
            vec![
                changed(&[FAVORITES], Some(&[FAVORITES])),
                changed(&[], Some(&[FAVORITES])),
            ],
        );
        assert_eq!(results[0].outcome, EventOutcome::Error, "{status}");
        assert_eq!(
            results[0].category,
            Some(ErrorCategoryWire::Other),
            "{status}"
        );
        assert_eq!(results[0].code.as_deref(), Some("remote.not_acknowledged"));
        // The event behind it carries the same category and is not attempted.
        assert_eq!(
            results[1].category,
            Some(ErrorCategoryWire::Other),
            "{status}"
        );
        assert_eq!(results[1].code.as_deref(), Some("previous.not_applied"));
        assert_eq!(writes(&host).len(), 1, "{status}");
    }

    // The connection dropping right after the write is the same unknown outcome, not Network.
    let host = server(BETA, &[favorites(), weekend()], fixtures::USER_ADMIN)
        .respond_then_fail(Method::Get, &collection_url(FAVORITES), &[(200, &before)])
        .respond(Method::Patch, &collection_url(FAVORITES), 204, []);
    let result = push_one(&host, BETA, changed(&[FAVORITES], Some(&[FAVORITES])));
    assert_eq!(result.outcome, EventOutcome::Error);
    assert_eq!(result.category, Some(ErrorCategoryWire::Other));
    assert_eq!(result.code.as_deref(), Some("remote.not_acknowledged"));
    assert_eq!(writes(&host).len(), 1);

    // A read-back that works and shows the change is still a success.
    let host = server(BETA, &[favorites(), weekend()], fixtures::USER_ADMIN)
        .respond_in_turn(
            Method::Get,
            &collection_url(FAVORITES),
            &[(200, &before), (200, &after)],
        )
        .respond(Method::Patch, &collection_url(FAVORITES), 204, []);
    let result = push_one(&host, BETA, changed(&[FAVORITES], Some(&[FAVORITES])));
    assert_eq!(result.outcome, EventOutcome::Ok);
}

#[test]
fn a_write_komga_rejects_is_reported_without_its_response() {
    for (status, code, category) in [
        (400, "collection.rejected", ErrorCategoryWire::Other),
        (403, "remote.rejected", ErrorCategoryWire::Unauthorized),
        (404, "remote.not_found", ErrorCategoryWire::NotFound),
        (500, "remote.server_error", ErrorCategoryWire::Server),
    ] {
        let host = server(BETA, &[favorites(), weekend()], fixtures::USER_ADMIN)
            .respond(
                Method::Get,
                &collection_url(FAVORITES),
                200,
                favorites().to_string(),
            )
            .respond(
                Method::Patch,
                &collection_url(FAVORITES),
                status,
                "private-content",
            );
        let result = push_one(&host, BETA, changed(&[FAVORITES], Some(&[FAVORITES])));
        assert_eq!(result.category, Some(category), "{status}");
        assert_eq!(result.code.as_deref(), Some(code), "{status}");
    }
}

#[test]
fn a_batch_stops_after_a_category_change_whose_outcome_is_unknown() {
    // Beta joins both collections: the first write works, the second fails, and the event after
    // them is not attempted.
    let favorites_after = collection(FAVORITES, "Favorites", &[ALPHA, GAMMA, BETA], false);
    let host = server(
        BETA,
        &[favorites(), collection(WEEKEND, "Weekend", &[ALPHA], false)],
        fixtures::USER_ADMIN,
    )
    .respond_in_turn(
        Method::Get,
        &collection_url(FAVORITES),
        &[
            (200, &favorites().to_string()),
            (200, &favorites_after.to_string()),
        ],
    )
    .respond(Method::Patch, &collection_url(FAVORITES), 204, [])
    .respond(
        Method::Get,
        &collection_url(WEEKEND),
        200,
        collection(WEEKEND, "Weekend", &[ALPHA], false).to_string(),
    )
    .respond(
        Method::Patch,
        &collection_url(WEEKEND),
        500,
        "private-content",
    );
    let results = push_events(
        &host,
        BETA,
        vec![
            changed(&[FAVORITES, WEEKEND], Some(&[FAVORITES, WEEKEND])),
            changed(&[], Some(&[FAVORITES, WEEKEND])),
        ],
    );
    assert_eq!(results[0].outcome, EventOutcome::Error);
    assert_eq!(results[0].code.as_deref(), Some("remote.server_error"));
    assert_eq!(results[1].code.as_deref(), Some("previous.not_applied"));
    // The first collection was changed and the second was attempted; nothing else was.
    let sent: Vec<String> = writes(&host)
        .into_iter()
        .map(|request| request.url)
        .collect();
    assert_eq!(sent, [collection_url(FAVORITES), collection_url(WEEKEND)]);
}

#[test]
fn a_category_change_needs_the_series_to_exist() {
    let host = FakeHost::configured().respond(Method::Get, &series_url(ALPHA), 404, "private");
    let result = push_one(&host, ALPHA, changed(&[FAVORITES], Some(&[FAVORITES])));
    assert_eq!(result.category, Some(ErrorCategoryWire::NotFound));

    let mut trashed: Value = serde_json::from_str(&series(ALPHA, 0, 0, 3)).unwrap();
    trashed["deleted"] = json!(true);
    let host =
        FakeHost::configured().respond(Method::Get, &series_url(ALPHA), 200, trashed.to_string());
    let result = push_one(&host, ALPHA, changed(&[FAVORITES], Some(&[FAVORITES])));
    assert_eq!(result.category, Some(ErrorCategoryWire::NotFound));
    assert!(writes(&host).is_empty());
}

#[test]
fn an_entry_key_that_could_widen_the_target_is_refused_before_any_request() {
    for key in ["../series", "a/b", "a?x=1", ""] {
        let host = FakeHost::configured();
        let result = push_one(&host, key, changed(&[FAVORITES], Some(&[FAVORITES])));
        assert_eq!(result.code.as_deref(), Some("key.invalid"), "{key:?}");
        assert!(host.requests().is_empty(), "{key:?}");
    }
}

#[test]
fn collection_failures_keep_their_categories_in_a_pull() {
    let host = FakeHost::configured()
        .respond(Method::Get, &series_url(ALPHA), 200, series(ALPHA, 0, 0, 3))
        .respond(Method::Get, &list_url(), 401, "private");
    let request = pull_request(PullScope::Entry, Some(ALPHA), &[SyncTopic::Categories]);
    let error = Error::from(sync::pull(&host, &request).unwrap_err());
    assert_eq!(error.category(), ErrorCategory::Unauthorized);
    assert!(!message(error).contains("private"));
}
