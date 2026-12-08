//! Categories: Ito's categories as the user's own Kavita collections.

use ito_rs::sync::{
    EntryRef, EventCategory, EventOutcome, MediaKindWire, SyncEvent, SyncEventEnvelope,
    SyncPushRequest, SyncPushResponse,
};
use serde_json::{Value, json};

use crate::host::Method;
use crate::sync;
use crate::testing::{BASE, FakeHost, fixtures, pagination};

const MEMBERS: &str = "/api/Series/series-by-collection?collectionId=6&PageNumber=1&PageSize=500";
const ALPHA_BETA: &str = r#"[{"id":1,"name":"Alpha Series"},{"id":2,"name":"Beta Series"}]"#;
const ALPHA_BETA_DELTA: &str = r#"[{"id":1,"name":"Alpha Series"},{"id":2,"name":"Beta Series"},{"id":5,"name":"Delta Series"}]"#;
const BETA: &str = r#"[{"id":2,"name":"Beta Series"}]"#;

fn category(remote_id: Option<&str>) -> EventCategory {
    EventCategory {
        ito_name: "Favorites".to_owned(),
        remote_id: remote_id.map(str::to_owned),
    }
}

fn changed(desired: Vec<EventCategory>, managed: Option<&[&str]>) -> SyncEvent {
    SyncEvent::CategoriesChanged {
        categories: desired,
        managed_remote_ids: managed.map(|ids| ids.iter().map(|id| (*id).to_owned()).collect()),
    }
}

fn push(host: &FakeHost, series: &str, event: SyncEvent) -> SyncPushResponse {
    let request = SyncPushRequest {
        v: 1,
        now_ms: 0,
        entry: EntryRef {
            kind: MediaKindWire::Manga,
            key: series.to_owned(),
        },
        events: vec![SyncEventEnvelope { id: 1, event }],
    };
    sync::push(host, &request).expect("a push response")
}

fn writes(host: &FakeHost) -> Vec<String> {
    host.calls()
        .into_iter()
        .filter(|c| c.starts_with("Post"))
        .collect()
}

fn body_of(host: &FakeHost, path: &str) -> Value {
    let request = host
        .requests()
        .into_iter()
        .find(|request| request.url.ends_with(path))
        .unwrap_or_else(|| panic!("no request to {path}"));
    serde_json::from_slice(request.body.as_deref().unwrap()).unwrap()
}

/// A host for series `series`, which is in the collections `member_of` (a captured list) and
/// whose collection 6 lists `members` in turn as it is read.
fn host(series: &str, series_json: &str, member_of: &str, members: &[&str]) -> FakeHost {
    let turns: Vec<(&str, String)> = members
        .iter()
        .map(|body| {
            let count = serde_json::from_str::<Vec<Value>>(body).unwrap().len() as i64;
            (*body, pagination(1, 500, count, 1))
        })
        .collect();
    FakeHost::configured()
        .respond(
            Method::Get,
            &format!("{BASE}/api/Series/{series}"),
            200,
            series_json,
        )
        .json(
            Method::Get,
            "/api/Collection?ownedOnly=true",
            fixtures::COLLECTIONS_OWNED,
        )
        .json(
            Method::Get,
            &format!("/api/Collection/all-series?seriesId={series}&ownedOnly=true"),
            member_of,
        )
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(
            Method::Get,
            "/api/Collection/single?collectionId=6",
            fixtures::COLLECTION_6,
        )
        .paged_in_turn(Method::Get, MEMBERS, &turns)
        .respond(
            Method::Post,
            &format!("{BASE}/api/Collection/update-for-series"),
            200,
            "",
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/Collection/update-series"),
            200,
            "Collection updated successfully",
        )
}

const DELTA: &str = r#"{"id":5,"name":"Delta Series","libraryId":1}"#;

#[test]
fn only_the_collections_the_account_owns_are_categories() {
    let host = FakeHost::configured().json(
        Method::Get,
        "/api/Collection?ownedOnly=true",
        fixtures::COLLECTIONS_OWNED,
    );
    let client = crate::api::Client::connect(&host).unwrap();
    let categories = sync::categories(&client).unwrap();
    assert_eq!(
        categories
            .iter()
            .map(|c| (c.id.as_str(), c.name.as_str()))
            .collect::<Vec<_>>(),
        [("6", "Favorites")]
    );
    assert_eq!(host.calls(), ["Get /api/Collection?ownedOnly=true"]);
}

#[test]
fn a_desired_collection_the_series_is_not_in_is_added_by_merging_and_read_back() {
    let host = host("5", DELTA, "[]", &[ALPHA_BETA, ALPHA_BETA_DELTA]);
    let response = push(&host, "5", changed(vec![category(Some("6"))], Some(&["6"])));
    assert_eq!(response.results[0].outcome, EventOutcome::Ok);
    assert_eq!(
        body_of(&host, "/update-for-series"),
        json!({ "collectionTagId": 6, "collectionTagTitle": "Favorites", "seriesIds": [5] })
    );
    assert_eq!(writes(&host), ["Post /api/Collection/update-for-series"]);
}

#[test]
fn an_add_kavita_does_not_show_afterwards_is_unconfirmed() {
    let host = host("5", DELTA, "[]", &[ALPHA_BETA]);
    let response = push(&host, "5", changed(vec![category(Some("6"))], Some(&["6"])));
    assert_eq!(response.results[0].outcome, EventOutcome::Error);
}

#[test]
fn a_managed_collection_the_series_leaves_loses_only_that_series() {
    let host = host(
        "1",
        fixtures::SERIES_1,
        fixtures::COLLECTIONS_OF_SERIES_1,
        &[ALPHA_BETA, BETA],
    );
    let response = push(&host, "1", changed(Vec::new(), Some(&["6"])));
    assert_eq!(response.results[0].outcome, EventOutcome::Ok);
    assert_eq!(
        body_of(&host, "/update-series"),
        json!({
            "tag": { "id": 6, "title": "Favorites", "summary": "", "promoted": false, "coverImageLocked": false },
            "seriesIdsToRemove": [1]
        })
    );
}

#[test]
fn without_a_managed_list_nothing_is_ever_removed() {
    let host = host(
        "1",
        fixtures::SERIES_1,
        fixtures::COLLECTIONS_OF_SERIES_1,
        &[ALPHA_BETA],
    );
    let response = push(&host, "1", changed(Vec::new(), None));
    assert_eq!(response.results[0].outcome, EventOutcome::AlreadyApplied);
    assert!(writes(&host).is_empty());

    // Nor is a collection Ito does not manage touched, whatever the desired set says.
    let host = host_with_other_managed();
    let response = push(&host, "1", changed(Vec::new(), Some(&["99"])));
    assert_eq!(response.results[0].outcome, EventOutcome::AlreadyApplied);
    assert!(writes(&host).is_empty());
}

fn host_with_other_managed() -> FakeHost {
    host(
        "1",
        fixtures::SERIES_1,
        fixtures::COLLECTIONS_OF_SERIES_1,
        &[ALPHA_BETA],
    )
}

#[test]
fn a_series_already_where_it_should_be_changes_nothing() {
    let host = host(
        "1",
        fixtures::SERIES_1,
        fixtures::COLLECTIONS_OF_SERIES_1,
        &[ALPHA_BETA],
    );
    let response = push(&host, "1", changed(vec![category(Some("6"))], Some(&["6"])));
    assert_eq!(response.results[0].outcome, EventOutcome::AlreadyApplied);
    assert!(writes(&host).is_empty());
}

#[test]
fn categories_ito_has_not_mapped_to_a_collection_are_ignored() {
    let host = host("5", DELTA, "[]", &[ALPHA_BETA]);
    let response = push(&host, "5", changed(vec![category(None)], Some(&[])));
    assert_eq!(response.results[0].outcome, EventOutcome::AlreadyApplied);
    assert!(writes(&host).is_empty());
}

#[test]
fn a_collection_ito_does_not_manage_cannot_be_asked_for() {
    let host = host("5", DELTA, "[]", &[ALPHA_BETA]);
    let response = push(&host, "5", changed(vec![category(Some("6"))], Some(&["7"])));
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("category.unmanaged")
    );
    // Decided before any collection is even read.
    assert_eq!(host.calls(), ["Get /api/Series/5"]);
}

#[test]
fn a_collection_the_account_does_not_own_cannot_be_written() {
    // 7 is the administrator's shared collection: visible to the reader, not theirs.
    let host = host("5", DELTA, "[]", &[ALPHA_BETA]);
    let response = push(&host, "5", changed(vec![category(Some("7"))], Some(&["7"])));
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("category.unknown")
    );
    assert!(writes(&host).is_empty());
}

#[test]
fn taking_a_collections_last_series_is_refused_because_kavita_would_delete_it() {
    let single = fixtures::COLLECTIONS_OWNED.replace(r#""itemCount": 2"#, r#""itemCount": 1"#);
    let host = FakeHost::configured()
        .respond(
            Method::Get,
            &format!("{BASE}/api/Series/1"),
            200,
            fixtures::SERIES_1,
        )
        .respond(
            Method::Get,
            &format!("{BASE}/api/Collection?ownedOnly=true"),
            200,
            single.clone(),
        )
        .json(
            Method::Get,
            "/api/Collection/all-series?seriesId=1&ownedOnly=true",
            &single,
        )
        .json(
            Method::Get,
            "/api/Collection/single?collectionId=6",
            &fixtures::COLLECTION_6.replace(r#""itemCount": 2"#, r#""itemCount": 1"#),
        )
        .paged(
            Method::Get,
            MEMBERS,
            r#"[{"id":1,"name":"Alpha Series"}]"#,
            &pagination(1, 500, 1, 1),
        )
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER);
    assert_ne!(
        single,
        fixtures::COLLECTIONS_OWNED,
        "the fixture's count was lowered"
    );
    let response = push(&host, "1", changed(Vec::new(), Some(&["6"])));
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("collection.would_be_empty")
    );
    assert!(writes(&host).is_empty());
}

#[test]
fn a_read_only_account_changes_no_collection() {
    let host = host("5", DELTA, "[]", &[ALPHA_BETA]).json(
        Method::Get,
        "/api/Account",
        fixtures::ACCOUNT_READ_ONLY,
    );
    let response = push(&host, "5", changed(vec![category(Some("6"))], Some(&["6"])));
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("account.read_only")
    );
    assert!(writes(&host).is_empty());
}

#[test]
fn a_collection_that_vanished_between_the_plan_and_the_write_is_not_recreated() {
    let host = host("5", DELTA, "[]", &[ALPHA_BETA]).respond(
        Method::Get,
        &format!("{BASE}/api/Collection/single?collectionId=6"),
        404,
        "",
    );
    let response = push(&host, "5", changed(vec![category(Some("6"))], Some(&["6"])));
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("remote.not_found")
    );
    assert!(writes(&host).is_empty());
}

#[test]
fn an_empty_title_never_reaches_kavita_as_an_empty_string() {
    let untitled = fixtures::COLLECTION_6.replace("Favorites", "  ");
    let host = host("5", DELTA, "[]", &[ALPHA_BETA, ALPHA_BETA_DELTA]).json(
        Method::Get,
        "/api/Collection/single?collectionId=6",
        &untitled,
    );
    push(&host, "5", changed(vec![category(Some("6"))], Some(&["6"])));
    assert_eq!(
        body_of(&host, "/update-for-series")["collectionTagTitle"],
        "Collection"
    );
}

/// Series 5 is in collection 8 (which holds only it) and not in collection 6 (which holds two
/// others); both are owned. Collection 8's fresh record is `solo`, and `solo_single` is what
/// Kavita answers when it is read.
fn two_collections(solo_single: (i32, &str)) -> FakeHost {
    let owned = json!([
        { "id": 6, "title": "Favorites", "itemCount": 2, "owner": "reader" },
        { "id": 8, "title": "Solo", "itemCount": 2, "owner": "reader" },
    ])
    .to_string();
    let of_series =
        json!([{ "id": 8, "title": "Solo", "itemCount": 2, "owner": "reader" }]).to_string();
    FakeHost::configured()
        .respond(Method::Get, &format!("{BASE}/api/Series/5"), 200, DELTA)
        .json(Method::Get, "/api/Collection?ownedOnly=true", &owned)
        .json(
            Method::Get,
            "/api/Collection/all-series?seriesId=5&ownedOnly=true",
            &of_series,
        )
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(
            Method::Get,
            "/api/Collection/single?collectionId=6",
            fixtures::COLLECTION_6,
        )
        .respond(
            Method::Get,
            &format!("{BASE}/api/Collection/single?collectionId=8"),
            solo_single.0,
            solo_single.1,
        )
        .paged(Method::Get, MEMBERS, ALPHA_BETA, &pagination(1, 500, 2, 1))
        .paged(
            Method::Get,
            "/api/Series/series-by-collection?collectionId=8&PageNumber=1&PageSize=500",
            r#"[{"id":5,"name":"Delta Series"}]"#,
            &pagination(1, 500, 1, 1),
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/Collection/update-for-series"),
            200,
            "",
        )
        .respond(
            Method::Post,
            &format!("{BASE}/api/Collection/update-series"),
            200,
            "",
        )
}

#[test]
fn a_refusal_later_in_the_plan_changes_nothing_earlier_in_it() {
    // The add to collection 6 comes first, but removing series 5 from collection 8 would take
    // its last series: the whole event is refused before the add is written.
    let solo = fixtures::COLLECTION_6
        .replace(r#""id": 6"#, r#""id": 8"#)
        .replace("Favorites", "Solo")
        .replace(r#""itemCount": 2"#, r#""itemCount": 1"#);
    let host = two_collections((200, &solo));
    let response = push(
        &host,
        "5",
        changed(vec![category(Some("6"))], Some(&["6", "8"])),
    );
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("collection.would_be_empty")
    );
    assert!(writes(&host).is_empty(), "{:?}", host.calls());
}

#[test]
fn a_collection_that_has_gone_stops_the_event_before_the_first_write() {
    let host = two_collections((404, ""));
    let response = push(
        &host,
        "5",
        changed(vec![category(Some("6"))], Some(&["6", "8"])),
    );
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("remote.not_found")
    );
    assert!(writes(&host).is_empty(), "{:?}", host.calls());
}

#[test]
fn a_membership_read_that_fails_after_a_collection_write_is_unconfirmed() {
    // The read before the write is fine; the one after it is not JSON.
    let host = host("5", DELTA, "[]", &[ALPHA_BETA]).paged_in_turn(
        Method::Get,
        MEMBERS,
        &[
            (ALPHA_BETA, pagination(1, 500, 2, 1)),
            ("not json", pagination(1, 500, 2, 1)),
        ],
    );
    let response = push(&host, "5", changed(vec![category(Some("6"))], Some(&["6"])));
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("remote.not_acknowledged")
    );
    assert_eq!(writes(&host), ["Post /api/Collection/update-for-series"]);
}
