//! Management pages: Libraries, Collections, Reading lists, Want to Read, Account and Server.

use std::collections::BTreeMap;

use ito_rs::pages::{ManagementPage, Navigation, PageRequest, Row};
use ito_rs::wire::Envelope;

use crate::host::Method;
use crate::management::{
    self, ACCOUNT, COLLECTION, COLLECTIONS, LIBRARIES, READING_LIST, READING_LISTS, SERVER,
    WANT_TO_READ,
};
use crate::testing::{BASE, FakeHost, fixtures, message, pagination};

fn page_request(
    page_id: &str,
    params: &[(&str, &str)],
    cursor: Option<&str>,
    limit: u32,
) -> PageRequest {
    PageRequest {
        v: 1,
        now_ms: 0,
        page_id: page_id.to_owned(),
        params: params
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<BTreeMap<_, _>>(),
        cursor: cursor.map(str::to_owned),
        query: None,
        filters: BTreeMap::new(),
        limit,
    }
}

fn rows(page: &ManagementPage) -> Vec<&Row> {
    page.sections
        .iter()
        .flat_map(|section| &section.rows)
        .collect()
}

fn titles(page: &ManagementPage) -> Vec<&str> {
    rows(page).iter().map(|row| row.title.as_str()).collect()
}

fn entry_key(row: &Row) -> Option<&str> {
    match &row.navigation {
        Some(Navigation::Entry { entry }) => Some(entry.key.as_str()),
        _ => None,
    }
}

/// Everything a page says, as one string, for checking it never holds a secret.
fn everything(page: &ManagementPage) -> String {
    serde_json::to_string(page).unwrap()
}

fn reader() -> FakeHost {
    FakeHost::configured().json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
}

#[test]
fn the_index_lists_every_page_and_validates() {
    let index = management::index();
    index.validate().unwrap();
    let ids: Vec<_> = index.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "libraries",
            "collections",
            "reading_lists",
            "want_to_read",
            "account",
            "server"
        ]
    );
}

#[test]
fn libraries_show_their_kind_and_last_scan_with_job_menus_by_role() {
    let host = reader().json(Method::Get, "/api/Library/libraries", fixtures::LIBRARIES);
    let page = management::page(&host, &page_request(LIBRARIES, &[], None, 100)).unwrap();
    assert_eq!(titles(&page), ["Books", "Comics", "Manga"]);
    let subtitles: Vec<_> = rows(&page)
        .iter()
        .map(|r| r.subtitle.clone().unwrap())
        .collect();
    assert!(
        subtitles[0].starts_with("Books · scanned 2026-12-08"),
        "{subtitles:?}"
    );
    assert!(subtitles[1].starts_with("Comics · "));
    assert!(subtitles[2].starts_with("Manga · "));
    let menu = &rows(&page)[0].actions;
    assert_eq!(menu.len(), 4);
    assert!(
        menu.iter().all(|action| !action.enabled),
        "a reader cannot run jobs"
    );
    // The path of a library folder is the server's business, not the page's.
    assert!(!everything(&page).contains("/library/"));
}

#[test]
fn libraries_page_by_offset() {
    let host = reader().json(Method::Get, "/api/Library/libraries", fixtures::LIBRARIES);
    let first = management::page(&host, &page_request(LIBRARIES, &[], None, 2)).unwrap();
    assert_eq!(titles(&first), ["Books", "Comics"]);
    assert_eq!(first.next_cursor.as_deref(), Some("2"));
    let second = management::page(&host, &page_request(LIBRARIES, &[], Some("2"), 2)).unwrap();
    assert_eq!(titles(&second), ["Manga"]);
    assert_eq!(second.next_cursor, None);
    assert!(management::page(&host, &page_request(LIBRARIES, &[], Some("9"), 2)).is_err());
    assert!(management::page(&host, &page_request(LIBRARIES, &[], Some("x"), 2)).is_err());
}

#[test]
fn collections_mark_shared_ones_and_say_who_made_them() {
    let host = reader().json(
        Method::Get,
        "/api/Collection?ownedOnly=false",
        fixtures::COLLECTIONS_VISIBLE,
    );
    let page = management::page(&host, &page_request(COLLECTIONS, &[], None, 100)).unwrap();
    let rows = rows(&page);
    assert_eq!(
        rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(),
        ["Favorites", "Staff Picks"]
    );
    assert_eq!(rows[0].subtitle.as_deref(), Some("2 series"));
    assert_eq!(rows[0].detail, None);
    assert_eq!(rows[1].subtitle.as_deref(), Some("1 series"));
    assert_eq!(rows[1].detail.as_deref(), Some("By admin"));
    assert_eq!(rows[1].badges.len(), 1);
    assert!(matches!(
        &rows[0].navigation,
        Some(Navigation::Page { page_id, params }) if page_id == "collection" && params["id"] == "6"
    ));
}

#[test]
fn a_collection_lists_its_series_with_progress_and_pages_on() {
    let host = FakeHost::configured()
        .json(
            Method::Get,
            "/api/Collection/single?collectionId=6",
            fixtures::COLLECTION_6,
        )
        .paged(
            Method::Get,
            "/api/Series/series-by-collection?collectionId=6&PageNumber=1&PageSize=1",
            fixtures::COLLECTION_SERIES,
            &pagination(1, 1, 2, 2),
        )
        .paged(
            Method::Get,
            "/api/Series/series-by-collection?collectionId=6&PageNumber=2&PageSize=1",
            fixtures::COLLECTION_SERIES,
            &pagination(2, 1, 2, 2),
        );
    let first =
        management::page(&host, &page_request(COLLECTION, &[("id", "6")], None, 1)).unwrap();
    assert_eq!(first.title, "Favorites");
    assert_eq!(first.next_cursor.as_deref(), Some("2:1"));
    let row = rows(&first)[0];
    assert_eq!(entry_key(row), Some("1"));
    assert_eq!(
        row.progress.as_ref().and_then(|p| p.value),
        Some(2.0 / 15.0)
    );

    let second = management::page(
        &host,
        &page_request(COLLECTION, &[("id", "6")], Some("2:1"), 1),
    )
    .unwrap();
    assert_eq!(second.next_cursor, None);
}

#[test]
fn page_parameters_and_cursors_are_checked_before_any_request() {
    let host = FakeHost::configured();
    for request in [
        page_request(COLLECTION, &[], None, 10),
        page_request(COLLECTION, &[("id", "../6")], None, 10),
        page_request(COLLECTION, &[("id", "6")], Some("0:10"), 10),
        page_request(COLLECTION, &[("id", "6")], Some("1:0"), 10),
        page_request(COLLECTION, &[("id", "6")], Some("1:101"), 10),
        page_request(COLLECTION, &[("id", "6")], Some("junk"), 10),
        page_request("nope", &[], None, 10),
    ] {
        assert!(management::page(&host, &request).is_err(), "{request:?}");
    }
    let mut stale = page_request(ACCOUNT, &[], None, 10);
    stale.v = 2;
    assert!(management::page(&host, &stale).is_err());
    assert!(host.requests().is_empty());
}

#[test]
fn reading_lists_mark_shared_ones_and_open_their_items() {
    let host = reader().paged(
        Method::Post,
        "/api/ReadingList/lists?PageNumber=1&PageSize=100&includePromoted=true&sortByLastModified=false",
        fixtures::READING_LISTS,
        &pagination(1, 100, 2, 1),
    );
    let page = management::page(&host, &page_request(READING_LISTS, &[], None, 100)).unwrap();
    let rows = rows(&page);
    assert_eq!(
        rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(),
        ["Admin Queue", "Night Reads"]
    );
    assert_eq!(rows[0].detail.as_deref(), Some("By admin"));
    assert_eq!(rows[1].subtitle.as_deref(), Some("6 chapters"));
    assert_eq!(page.next_cursor, None);
}

#[test]
fn a_reading_list_shows_each_chapter_with_progress_and_links_to_its_series() {
    let host = FakeHost::configured()
        .json(
            Method::Get,
            "/api/ReadingList?readingListId=2",
            fixtures::READING_LIST_2,
        )
        .json(
            Method::Get,
            "/api/ReadingList/items?readingListId=2",
            fixtures::READING_LIST_ITEMS,
        );
    let page =
        management::page(&host, &page_request(READING_LIST, &[("id", "2")], None, 4)).unwrap();
    assert_eq!(page.title, "Night Reads");
    assert_eq!(rows(&page).len(), 4);
    assert_eq!(page.next_cursor.as_deref(), Some("4"));
    assert!(rows(&page).iter().all(|row| entry_key(row) == Some("5")));
    let ids: Vec<_> = rows(&page).iter().map(|r| r.id.clone()).collect();
    let unique: std::collections::BTreeSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "row ids are unique");

    let rest = management::page(
        &host,
        &page_request(READING_LIST, &[("id", "2")], Some("4"), 4),
    )
    .unwrap();
    assert_eq!(rows(&rest).len(), 2);
    assert_eq!(rest.next_cursor, None);
}

#[test]
fn want_to_read_lists_the_series_and_links_to_each() {
    let host = FakeHost::configured().paged(
        Method::Post,
        "/api/want-to-read/v2?PageNumber=1&PageSize=100",
        fixtures::WANT_TO_READ,
        &pagination(1, 100, 2, 1),
    );
    let page = management::page(&host, &page_request(WANT_TO_READ, &[], None, 100)).unwrap();
    assert_eq!(titles(&page), ["Beta Series", "Gamma Series"]);
    assert_eq!(entry_key(rows(&page)[0]), Some("2"));
    assert!(page.empty.is_none());

    let empty = FakeHost::configured().paged(
        Method::Post,
        "/api/want-to-read/v2?PageNumber=1&PageSize=100",
        "[]",
        &pagination(1, 100, 0, 0),
    );
    let page = management::page(&empty, &page_request(WANT_TO_READ, &[], None, 100)).unwrap();
    assert!(page.empty.is_some());
}

#[test]
fn a_paging_header_that_promises_more_but_sends_nothing_is_an_error_not_a_loop() {
    let host = FakeHost::configured().paged(
        Method::Post,
        "/api/want-to-read/v2?PageNumber=1&PageSize=100",
        "[]",
        &pagination(1, 100, 500, 5),
    );
    assert!(management::page(&host, &page_request(WANT_TO_READ, &[], None, 100)).is_err());
}

#[test]
fn the_account_page_shows_roles_and_key_names_and_never_a_key() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(Method::Get, "/api/Library/libraries", fixtures::LIBRARIES)
        .json(Method::Get, "/api/Account/auth-keys", fixtures::AUTH_KEYS);
    let page = management::page(&host, &page_request(ACCOUNT, &[], None, 100)).unwrap();
    let all = everything(&page);
    assert!(!all.contains(fixtures::SECRET_MARKER) && !all.contains("test-api-key"));
    let by_id: BTreeMap<_, _> = rows(&page).into_iter().map(|r| (r.id.clone(), r)).collect();
    assert_eq!(by_id["user"].title, "reader");
    assert_eq!(
        by_id["roles"].detail.as_deref(),
        Some("Standard, Download, Bookmark, Login")
    );
    assert_eq!(by_id["libraries"].detail.as_deref(), Some("3 libraries"));
    let keys: Vec<_> = by_id
        .iter()
        .filter(|(id, _)| id.starts_with("key."))
        .collect();
    assert_eq!(keys.len(), 3);
    assert!(keys.iter().any(|(_, r)| r.title == "opds"));
    assert!(
        keys[0]
            .1
            .subtitle
            .as_deref()
            .unwrap()
            .contains("never expires")
    );
    assert!(by_id.contains_key("web"));
}

#[test]
fn the_account_page_survives_a_server_without_key_listing() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(Method::Get, "/api/Library/libraries", "[]")
        .respond(
            Method::Get,
            &format!("{BASE}/api/Account/auth-keys"),
            404,
            "",
        );
    let page = management::page(&host, &page_request(ACCOUNT, &[], None, 100)).unwrap();
    assert!(page.sections.iter().all(|s| s.id != "keys"));
}

#[test]
fn a_failing_key_listing_is_an_error_not_a_silently_missing_section() {
    for (status, body) in [(500, ""), (403, ""), (200, "not json")] {
        let host = FakeHost::configured()
            .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
            .json(Method::Get, "/api/Library/libraries", "[]")
            .respond(
                Method::Get,
                &format!("{BASE}/api/Account/auth-keys"),
                status,
                body,
            );
        assert!(
            management::page(&host, &page_request(ACCOUNT, &[], None, 100)).is_err(),
            "{status}"
        );
    }
    // An unreachable server is not a missing endpoint either.
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(Method::Get, "/api/Library/libraries", "[]")
        .fail(Method::Get, &format!("{BASE}/api/Account/auth-keys"));
    assert!(management::page(&host, &page_request(ACCOUNT, &[], None, 100)).is_err());
}

#[test]
fn an_administrator_sees_the_server_version_statistics_jobs_and_actions() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_ADMIN)
        .json(
            Method::Get,
            "/api/Server/server-info-slim",
            fixtures::SERVER_INFO,
        )
        .json(
            Method::Get,
            "/api/Stats/server/stats",
            fixtures::SERVER_STATS,
        )
        .json(Method::Get, "/api/Server/jobs", fixtures::SERVER_JOBS);
    let page = management::page(&host, &page_request(SERVER, &[], None, 100)).unwrap();
    let by_id: BTreeMap<_, _> = rows(&page).into_iter().map(|r| (r.id.clone(), r)).collect();
    assert_eq!(by_id["version"].detail.as_deref(), Some("0.9.1.4"));
    assert_eq!(by_id["series"].detail.as_deref(), Some("6"));
    assert_eq!(by_id["size"].detail.as_deref(), Some("25.7 KB"));
    assert!(by_id.keys().any(|id| id.starts_with("job.")));
    assert_eq!(page.actions.iter().filter(|a| a.enabled).count(), 5);
    assert!(page.empty.is_none());
    // The install id identifies the server to Kavita's telemetry; it is not shown.
    assert!(!everything(&page).contains("installId"));
}

#[test]
fn a_standard_account_sees_why_the_server_page_is_empty_and_no_enabled_jobs() {
    let host = reader();
    let page = management::page(&host, &page_request(SERVER, &[], None, 100)).unwrap();
    assert_eq!(
        page.empty.as_ref().unwrap().title,
        "Administrator account needed"
    );
    assert!(page.actions.iter().all(|a| !a.enabled));
    assert_eq!(host.requests().len(), 1, "no admin endpoint is asked");
}

#[test]
fn a_server_that_refuses_an_administrator_we_thought_we_had_has_the_last_word() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_ADMIN)
        .respond(
            Method::Get,
            &format!("{BASE}/api/Server/server-info-slim"),
            403,
            "",
        );
    let page = management::page(&host, &page_request(SERVER, &[], None, 100)).unwrap();
    assert!(page.empty.is_some());
    assert!(page.actions.iter().all(|a| !a.enabled));
}

#[test]
fn a_server_error_on_the_server_page_is_an_error_not_an_empty_page() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_ADMIN)
        .respond(
            Method::Get,
            &format!("{BASE}/api/Server/server-info-slim"),
            500,
            "stack trace",
        );
    let error = management::page(&host, &page_request(SERVER, &[], None, 100)).unwrap_err();
    let text = message(error);
    assert!(
        text.contains("server error") && !text.contains("stack"),
        "{text}"
    );
}

#[test]
fn every_page_links_to_the_servers_web_app_without_credentials() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(Method::Get, "/api/Library/libraries", "[]")
        .json(Method::Get, "/api/Account/auth-keys", "[]");
    let page = management::page(&host, &page_request(ACCOUNT, &[], None, 100)).unwrap();
    let link = rows(&page).into_iter().find(|r| r.id == "web").unwrap();
    assert!(matches!(
        &link.navigation,
        Some(Navigation::ServerLink { relative_path }) if relative_path.is_empty()
    ));
}
