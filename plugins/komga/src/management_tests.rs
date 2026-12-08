//! The management pages and the connection check, against responses captured from a disposable
//! Komga 1.30.2.

use std::collections::BTreeMap;

use ito_rs::Error;
use ito_rs::error::ErrorCategory;
use ito_rs::pages::{ManagementPage, Navigation, PageRequest, RefreshPolicy, Row, RowStatus};
use ito_rs::sync::{EntryRef, MediaKindWire};
use ito_rs::wire::Envelope;
use serde_json::{Value, json};

use crate::host::Method;
use crate::testing::{BASE, FakeHost, fixtures, message};
use crate::{management, service};

const LIBRARY: &str = "0SEZQMZNY1J1K";
const FAVORITES: &str = "0SFCZQVJA4D1P";
const READLIST: &str = "0SFCZQWEJ44KR";

fn url(path: &str) -> String {
    format!("{BASE}{path}")
}

fn administrator() -> FakeHost {
    FakeHost::configured().json(Method::Get, "/api/v2/users/me", fixtures::USER_ADMIN)
}

fn request(page_id: &str, cursor: Option<&str>, limit: u32) -> PageRequest {
    PageRequest {
        v: 1,
        now_ms: 1,
        page_id: page_id.into(),
        params: BTreeMap::new(),
        cursor: cursor.map(str::to_owned),
        query: None,
        filters: BTreeMap::new(),
        limit,
    }
}

fn with_id(mut request: PageRequest, id: &str) -> PageRequest {
    request.params.insert("id".into(), id.into());
    request
}

fn rows(page: &ManagementPage) -> Vec<&Row> {
    page.sections.iter().flat_map(|s| &s.rows).collect()
}

fn titles(page: &ManagementPage) -> Vec<&str> {
    rows(page).iter().map(|row| row.title.as_str()).collect()
}

fn row_ids(page: &ManagementPage) -> Vec<&str> {
    rows(page).iter().map(|row| row.id.as_str()).collect()
}

fn page_of(host: &FakeHost, request: &PageRequest) -> ManagementPage {
    let page = management::page(host, request).unwrap();
    page.validate().expect("the SDK accepts the page");
    page
}

// ---- the index ------------------------------------------------------------------------------

#[test]
fn the_index_lists_every_page_a_person_can_open() {
    let index = management::index();
    index.validate().unwrap();
    let ids: Vec<&str> = index.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        ids,
        ["libraries", "collections", "readlists", "account", "server"]
    );
}

#[test]
fn a_page_the_plugin_does_not_have_is_refused_before_any_request() {
    let host = administrator();
    for id in ["downloads", "collection", "readlist", ""] {
        // `collection` and `readlist` need an `id`; the rest do not exist.
        assert!(
            management::page(&host, &request(id, None, 50)).is_err(),
            "{id:?}"
        );
    }
    let mut future = request("libraries", None, 50);
    future.v = 2;
    assert!(management::page(&host, &future).is_err());
    for id in ["../x", "a/b", "a?b"] {
        assert!(
            management::page(&host, &with_id(request("collection", None, 50), id)).is_err(),
            "{id:?}"
        );
        assert!(
            management::page(&host, &with_id(request("readlist", None, 50), id)).is_err(),
            "{id:?}"
        );
    }
    assert!(host.requests().is_empty());
}

// ---- libraries ------------------------------------------------------------------------------

fn libraries_host(account: &str) -> FakeHost {
    FakeHost::configured()
        .json(Method::Get, "/api/v2/users/me", account)
        .json(
            Method::Get,
            "/api/v1/libraries",
            fixtures::PLATFORM_LIBRARIES,
        )
}

#[test]
fn the_libraries_page_lists_libraries_with_their_jobs() {
    let page = page_of(
        &libraries_host(fixtures::USER_ADMIN),
        &request("libraries", None, 50),
    );
    assert_eq!(page.next_cursor, None);
    assert!(page.empty.is_none());
    assert_eq!(page.refresh, RefreshPolicy::Manual);
    let rows = rows(&page);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].id.as_str(), rows[0].title.as_str()),
        (LIBRARY, "Synthetic")
    );
    assert_eq!(rows[0].subtitle.as_deref(), Some("/data"));
    // Tapping a row never starts a job.
    assert!(rows[0].primary_action.is_none() && rows[0].navigation.is_none());
    let ids: Vec<&str> = rows[0].actions.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "library.scan",
            "library.scan_deep",
            "library.analyze",
            "library.refresh_metadata",
            "library.empty_trash"
        ]
    );
    assert!(rows[0].actions.iter().all(|action| action.enabled));
}

#[test]
fn the_libraries_page_disables_the_jobs_for_an_account_that_cannot_run_them() {
    let page = page_of(
        &libraries_host(fixtures::USER_STANDARD),
        &request("libraries", None, 50),
    );
    let actions = &rows(&page)[0].actions;
    assert_eq!(actions.len(), 5);
    assert!(actions.iter().all(|action| {
        !action.enabled
            && action
                .disabled_reason
                .as_deref()
                .is_some_and(|r| r.contains("administrator"))
    }));

    // A server without the account API leaves them available; Komga's 403 would decide.
    let host = FakeHost::configured()
        .respond(Method::Get, &url("/api/v2/users/me"), 404, "")
        .json(
            Method::Get,
            "/api/v1/libraries",
            fixtures::PLATFORM_LIBRARIES,
        );
    let page = page_of(&host, &request("libraries", None, 50));
    assert!(rows(&page)[0].actions.iter().all(|action| action.enabled));
}

#[test]
fn the_libraries_page_pages_flags_unavailable_libraries_and_says_when_empty() {
    let library: Value = serde_json::from_str(fixtures::PLATFORM_LIBRARIES).unwrap();
    let mut second = library[0].clone();
    second["id"] = json!("SECOND");
    second["name"] = json!("  ");
    second["unavailable"] = json!(true);
    let both = json!([library[0].clone(), second]).to_string();
    let host = administrator().json(Method::Get, "/api/v1/libraries", &both);
    let first = page_of(&host, &request("libraries", None, 1));
    assert_eq!(first.sections[0].rows.len(), 1);
    assert_eq!(first.next_cursor.as_deref(), Some("1"));
    let next = page_of(&host, &request("libraries", Some("1"), 1));
    let row = &next.sections[0].rows[0];
    // A library without a name is shown by its id; an unreachable folder is flagged.
    assert_eq!(row.title, "SECOND");
    assert_eq!(row.badges.len(), 1);
    assert_eq!(row.status, RowStatus::Warning);
    assert_eq!(next.next_cursor, None);
    assert!(management::page(&host, &request("libraries", Some("3"), 1)).is_err());
    assert!(management::page(&host, &request("libraries", Some("x"), 1)).is_err());

    let host = administrator().json(Method::Get, "/api/v1/libraries", "[]");
    let page = page_of(&host, &request("libraries", None, 50));
    assert!(page.empty.is_some() && page.sections[0].rows.is_empty());
}

// ---- collections ----------------------------------------------------------------------------

fn collections_url(window: &str) -> String {
    url(&format!("/api/v1/collections?{window}&sort=name,asc"))
}

#[test]
fn the_collections_page_lists_collections_and_opens_their_members() {
    let host = FakeHost::configured().respond(
        Method::Get,
        &collections_url("page=0&size=50"),
        200,
        fixtures::COLLECTIONS,
    );
    let page = page_of(&host, &request("collections", None, 50));
    assert_eq!(titles(&page), ["Favorites", "Weekend"]);
    assert_eq!(page.refresh, RefreshPolicy::OnAppear);
    assert_eq!(page.next_cursor, None);
    let rows = rows(&page);
    assert_eq!(rows[0].subtitle.as_deref(), Some("2 series"));
    assert_eq!(rows[1].subtitle.as_deref(), Some("1 series"));
    assert!(rows[0].badges.is_empty());
    assert_eq!(
        rows[1]
            .badges
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>(),
        ["Ordered"]
    );
    assert_eq!(
        rows[0].navigation,
        Some(Navigation::Page {
            page_id: "collection".into(),
            params: BTreeMap::from([("id".into(), FAVORITES.into())]),
        })
    );
    // The page is read-only: no row offers an action.
    assert!(rows.iter().all(|row| row.actions.is_empty()));
}

#[test]
fn a_collection_the_account_only_partly_sees_says_so() {
    let host = FakeHost::configured().respond(
        Method::Get,
        &collections_url("page=0&size=50"),
        200,
        fixtures::COLLECTIONS_RESTRICTED,
    );
    let page = page_of(&host, &request("collections", None, 50));
    let mixed = rows(&page)[1];
    assert_eq!(mixed.title, "Mixed");
    assert_eq!(mixed.subtitle.as_deref(), Some("1 visible series"));
    assert_eq!(mixed.badges[0].text, "Partly hidden");
    assert!(mixed.detail.is_some());
}

#[test]
fn collections_page_with_a_cursor_that_carries_the_size() {
    let mut first: Value = serde_json::from_str(fixtures::COLLECTIONS).unwrap();
    first["last"] = json!(false);
    let host = FakeHost::configured()
        .respond(
            Method::Get,
            &collections_url("page=0&size=2"),
            200,
            first.to_string(),
        )
        .respond(
            Method::Get,
            &collections_url("page=1&size=2"),
            200,
            fixtures::COLLECTIONS,
        );
    let page = page_of(&host, &request("collections", None, 2));
    assert_eq!(page.next_cursor.as_deref(), Some("1:2"));
    // Even if the host later asks for another size, the cursor keeps the pages lined up.
    let next = page_of(&host, &request("collections", Some("1:2"), 50));
    assert_eq!(next.next_cursor, None);

    for cursor in ["x", "1", "-1:2", "1:0", "1:101", "a:b", "1:2:3", "100001:2"] {
        let host = FakeHost::configured();
        assert!(
            management::page(&host, &request("collections", Some(cursor), 2)).is_err(),
            "{cursor:?}"
        );
        assert!(host.requests().is_empty(), "{cursor:?}");
    }

    // A page that promises more and is empty would repeat forever.
    let mut stuck: Value = serde_json::from_str(fixtures::COLLECTIONS).unwrap();
    stuck["content"] = json!([]);
    stuck["last"] = json!(false);
    let host = FakeHost::configured().respond(
        Method::Get,
        &collections_url("page=0&size=50"),
        200,
        stuck.to_string(),
    );
    assert!(management::page(&host, &request("collections", None, 50)).is_err());
}

#[test]
fn an_empty_server_has_no_collections_to_list() {
    let mut none: Value = serde_json::from_str(fixtures::COLLECTIONS).unwrap();
    none["content"] = json!([]);
    let host = FakeHost::configured().respond(
        Method::Get,
        &collections_url("page=0&size=50"),
        200,
        none.to_string(),
    );
    let page = page_of(&host, &request("collections", None, 50));
    assert!(page.empty.is_some());
}

#[test]
fn a_collection_page_lists_its_series_and_opens_them_in_ito() {
    let collection: Value = serde_json::from_str(fixtures::COLLECTIONS).unwrap();
    let host = FakeHost::configured()
        .respond(
            Method::Get,
            &url(&format!("/api/v1/collections/{FAVORITES}")),
            200,
            collection["content"][0].to_string(),
        )
        .respond(
            Method::Get,
            &url(&format!(
                "/api/v1/collections/{FAVORITES}/series?page=0&size=50"
            )),
            200,
            fixtures::COLLECTION_SERIES,
        );
    let page = page_of(&host, &with_id(request("collection", None, 50), FAVORITES));
    assert_eq!(page.title, "Favorites");
    assert_eq!(titles(&page), ["Alpha Series", "Gamma Series"]);
    let rows = rows(&page);
    assert_eq!(rows[0].subtitle.as_deref(), Some("3 books"));
    assert_eq!(
        rows[0].navigation,
        Some(Navigation::Entry {
            entry: EntryRef {
                kind: MediaKindWire::Manga,
                key: "0SFCWF84P4DHY".into(),
            }
        })
    );
}

#[test]
fn a_series_in_komgas_trash_is_shown_but_cannot_be_opened() {
    let collection: Value = serde_json::from_str(fixtures::COLLECTIONS).unwrap();
    let mut series: Value = serde_json::from_str(fixtures::COLLECTION_SERIES).unwrap();
    series["content"][0]["deleted"] = json!(true);
    let host = FakeHost::configured()
        .respond(
            Method::Get,
            &url(&format!("/api/v1/collections/{FAVORITES}")),
            200,
            collection["content"][0].to_string(),
        )
        .respond(
            Method::Get,
            &url(&format!(
                "/api/v1/collections/{FAVORITES}/series?page=0&size=50"
            )),
            200,
            series.to_string(),
        );
    let page = page_of(&host, &with_id(request("collection", None, 50), FAVORITES));
    let first = rows(&page)[0];
    assert!(first.navigation.is_none());
    assert_eq!(first.badges[0].text, "In Komga's trash");
    assert!(rows(&page)[1].navigation.is_some());
}

// ---- read lists -----------------------------------------------------------------------------

#[test]
fn the_read_lists_page_lists_read_lists_and_their_books() {
    let host = FakeHost::configured()
        .respond(
            Method::Get,
            &url("/api/v1/readlists?page=0&size=50&sort=name,asc"),
            200,
            fixtures::READLISTS,
        )
        .json(
            Method::Get,
            &format!("/api/v1/readlists/{READLIST}"),
            &serde_json::from_str::<Value>(fixtures::READLISTS).unwrap()["content"][0].to_string(),
        )
        .respond(
            Method::Get,
            &url(&format!(
                "/api/v1/readlists/{READLIST}/books?page=0&size=50"
            )),
            200,
            fixtures::READLIST_BOOKS,
        );
    let lists = page_of(&host, &request("readlists", None, 50));
    assert_eq!(titles(&lists), ["Alpha order"]);
    assert_eq!(rows(&lists)[0].subtitle.as_deref(), Some("2 books"));
    assert_eq!(
        rows(&lists)[0].navigation,
        Some(Navigation::Page {
            page_id: "readlist".into(),
            params: BTreeMap::from([("id".into(), READLIST.into())]),
        })
    );

    let books = page_of(&host, &with_id(request("readlist", None, 50), READLIST));
    assert_eq!(books.title, "Alpha order");
    assert_eq!(titles(&books), ["Alpha Series v01", "Alpha Series v02"]);
    assert_eq!(rows(&books)[0].subtitle.as_deref(), Some("Alpha Series"));
    assert!(rows(&books).iter().all(|row| row.navigation.is_none()));
}

#[test]
fn a_book_a_read_list_repeats_keeps_its_row_ids_distinct() {
    let mut books: Value = serde_json::from_str(fixtures::READLIST_BOOKS).unwrap();
    let first = books["content"][0].clone();
    books["content"].as_array_mut().unwrap().push(first);
    let host = FakeHost::configured()
        .json(
            Method::Get,
            &format!("/api/v1/readlists/{READLIST}"),
            &serde_json::from_str::<Value>(fixtures::READLISTS).unwrap()["content"][0].to_string(),
        )
        .respond(
            Method::Get,
            &url(&format!(
                "/api/v1/readlists/{READLIST}/books?page=0&size=50"
            )),
            200,
            books.to_string(),
        );
    let page = page_of(&host, &with_id(request("readlist", None, 50), READLIST));
    let ids = row_ids(&page);
    assert_eq!(ids.len(), 3);
    assert_eq!(
        ids.iter().collect::<std::collections::BTreeSet<_>>().len(),
        3,
        "{ids:?}"
    );
}

// ---- account --------------------------------------------------------------------------------

fn account_host() -> FakeHost {
    administrator().json(Method::Get, "/api/v2/users/me/api-keys", fixtures::API_KEYS)
}

#[test]
fn the_account_page_shows_the_user_their_roles_and_their_keys_by_comment() {
    let page = page_of(&account_host(), &request("account", None, 50));
    assert_eq!(
        row_ids(&page),
        [
            "user",
            "roles",
            "libraries",
            "key.0SFCWQ2Y243BX",
            "key.0SFCXDWRA4EKZ",
            "web"
        ]
    );
    let rows = rows(&page);
    assert_eq!(rows[0].title, "admin@example.test");
    assert_eq!(
        rows[1].detail.as_deref(),
        Some("Administrator, File download, Kobo sync, KOReader sync, Page streaming, User")
    );
    assert_eq!(rows[2].detail.as_deref(), Some("All libraries"));
    assert_eq!(rows[3].title, "probe key");
    assert_eq!(rows[3].subtitle.as_deref(), Some("Created 2026-12-08"));
    assert_eq!(rows[4].title, "live test key");
    // The web app opens from the server's own home page.
    assert_eq!(
        rows[5].navigation,
        Some(Navigation::ServerLink {
            relative_path: String::new()
        })
    );
}

#[test]
fn the_account_page_never_carries_an_api_key_s_value() {
    let page = page_of(&account_host(), &request("account", None, 50));
    let everything = serde_json::to_string(&page).unwrap();
    assert!(
        !everything.contains(fixtures::API_KEY_SECRET),
        "{everything}"
    );
    // Nor does any other plugin output that holds the parsed keys.
    let keys: Vec<crate::dto::ApiKeyDto> = serde_json::from_str(fixtures::API_KEYS).unwrap();
    assert!(!format!("{keys:?}").contains(fixtures::API_KEY_SECRET));
}

#[test]
fn the_account_page_copes_with_a_server_that_predates_the_account_api() {
    // No account API at all: say so, still offer the web app, and ask for nothing else.
    let host = FakeHost::configured().respond(Method::Get, &url("/api/v2/users/me"), 404, "");
    let page = page_of(&host, &request("account", None, 50));
    assert!(page.empty.is_some());
    assert_eq!(row_ids(&page), ["web"]);
    assert_eq!(host.requests().len(), 1);

    // An account API without key listing leaves the keys section out.
    let host = administrator().respond(Method::Get, &url("/api/v2/users/me/api-keys"), 404, "");
    let page = page_of(&host, &request("account", None, 50));
    assert_eq!(row_ids(&page), ["user", "roles", "libraries", "web"]);

    // No keys is said, not left as an empty section.
    let host = administrator().respond(Method::Get, &url("/api/v2/users/me/api-keys"), 200, "[]");
    let page = page_of(&host, &request("account", None, 50));
    assert_eq!(
        page.sections[1].footer.as_deref(),
        Some("This account has no API keys.")
    );
}

#[test]
fn a_user_limited_to_some_libraries_is_told_how_many() {
    let mut user: Value = serde_json::from_str(fixtures::USER_STANDARD).unwrap();
    user["sharedAllLibraries"] = json!(false);
    user["sharedLibrariesIds"] = json!(["A", "B"]);
    let host = FakeHost::configured()
        .json(Method::Get, "/api/v2/users/me", &user.to_string())
        .respond(Method::Get, &url("/api/v2/users/me/api-keys"), 200, "[]");
    let page = page_of(&host, &request("account", None, 50));
    assert_eq!(rows(&page)[1].detail.as_deref(), Some("User"));
    assert_eq!(rows(&page)[2].detail.as_deref(), Some("2 libraries"));
}

#[test]
fn an_account_that_is_rejected_is_reported_not_shown_as_empty() {
    let host =
        FakeHost::configured().respond(Method::Get, &url("/api/v2/users/me"), 401, "private");
    let error = Error::from(management::page(&host, &request("account", None, 50)).unwrap_err());
    assert_eq!(error.category(), ErrorCategory::Unauthorized);
    assert!(!message(error).contains("private"));
}

// ---- server ---------------------------------------------------------------------------------

#[test]
fn the_server_page_shows_komgas_version_to_an_administrator() {
    let host = administrator().json(Method::Get, "/actuator/info", fixtures::SERVER_INFO);
    let page = page_of(&host, &request("server", None, 50));
    assert_eq!(row_ids(&page), ["version", "commit", "java", "os", "web"]);
    let rows = rows(&page);
    assert_eq!(rows[0].detail.as_deref(), Some("1.30.2"));
    assert_eq!(rows[1].detail.as_deref(), Some("a5f3492"));
    assert_eq!(rows[2].detail.as_deref(), Some("25.0.5.1"));
    assert_eq!(rows[3].detail.as_deref(), Some("Linux aarch64"));
    // The queue is cleared from here, and the action says it affects every user.
    assert_eq!(page.actions.len(), 1);
    assert_eq!(page.actions[0].id, "queue.clear");
    assert!(page.actions[0].enabled);
    assert!(page.footer.unwrap().contains("everyone"));
}

#[test]
fn the_server_page_asks_a_standard_account_for_nothing() {
    let host =
        FakeHost::configured().json(Method::Get, "/api/v2/users/me", fixtures::USER_STANDARD);
    let page = page_of(&host, &request("server", None, 50));
    assert_eq!(
        page.empty.as_ref().unwrap().title,
        "Administrator account needed"
    );
    assert_eq!(row_ids(&page), ["web"]);
    assert!(!page.actions[0].enabled);
    // The actuator was never asked: only the account was read.
    assert_eq!(host.requests().len(), 1);
}

#[test]
fn a_403_from_the_server_info_is_the_administrator_requirement_not_an_error() {
    let host = FakeHost::configured()
        .respond(Method::Get, &url("/api/v2/users/me"), 404, "")
        .respond(Method::Get, &url("/actuator/info"), 403, "private");
    let page = page_of(&host, &request("server", None, 50));
    assert!(page.empty.is_some());
    assert!(!page.actions[0].enabled);

    // Anything else is a failure to show, not an empty page.
    let host = administrator().respond(Method::Get, &url("/actuator/info"), 500, "private");
    let error = Error::from(management::page(&host, &request("server", None, 50)).unwrap_err());
    assert_eq!(error.category(), ErrorCategory::Server);
}

// ---- test connection ------------------------------------------------------------------------

#[test]
fn the_connection_check_names_the_account_and_its_role() {
    let host = administrator().json(
        Method::Get,
        "/api/v1/libraries",
        fixtures::PLATFORM_LIBRARIES,
    );
    assert_eq!(
        service::test_connection(&host).unwrap(),
        "Connected to Komga as admin@example.test. This account is an administrator. 1 library is available."
    );

    let host = FakeHost::configured()
        .json(Method::Get, "/api/v2/users/me", fixtures::USER_STANDARD)
        .json(Method::Get, "/api/v1/libraries", "[]");
    let text = service::test_connection(&host).unwrap();
    assert!(
        text.starts_with("Connected to Komga as user@example.test."),
        "{text}"
    );
    assert!(text.contains("not an administrator"), "{text}");
    assert!(
        text.ends_with("No libraries are shared with this account."),
        "{text}"
    );
}

#[test]
fn the_connection_check_still_works_on_a_server_without_the_account_api() {
    let host = FakeHost::configured()
        .respond(Method::Get, &url("/api/v2/users/me"), 404, "")
        .json(
            Method::Get,
            "/api/v1/libraries",
            fixtures::PLATFORM_LIBRARIES,
        );
    assert_eq!(
        service::test_connection(&host).unwrap(),
        "Connected to Komga. 1 library is available."
    );
}

#[test]
fn the_connection_check_reports_rejected_credentials() {
    let host =
        FakeHost::configured().respond(Method::Get, &url("/api/v2/users/me"), 401, "private");
    let error = service::test_connection(&host).unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Unauthorized);
    assert_eq!(message(error), "Komga rejected the API key (HTTP 401).");
}
