//! The reader methods against responses captured from a real Kavita.

use ito_rs::models::manga::{Chapter, Manga, Status};
use ito_rs::models::{
    ContentKind, HomeComponent, HomeComponentValue, HomeLayout, Listing, PageContent,
};
use serde_json::json;

use crate::host::Method;
use crate::service::{self, home, manga_list, manga_update, page_list, search};
use crate::testing::{BASE, FakeHost, fixtures, message, pagination};

const ON_DECK: &str = "/api/Series/on-deck?PageNumber=1&PageSize=20";
const ADDED: &str = "/api/Series/recently-added-v2?PageNumber=1&PageSize=20";
const UPDATED: &str = "/api/Series/recently-updated-series";
const WANTED: &str = "/api/want-to-read/v2?PageNumber=1&PageSize=20";
const ALL: &str = "/api/Series/all-v2?PageNumber=1&PageSize=20";
const LIBRARIES: &str = "/api/Library/libraries";

fn home_host() -> FakeHost {
    FakeHost::configured()
        .json(Method::Post, ON_DECK, fixtures::ON_DECK)
        .json(Method::Post, ADDED, fixtures::RECENTLY_ADDED)
        .json(Method::Post, UPDATED, fixtures::RECENTLY_UPDATED)
        .json(Method::Post, WANTED, fixtures::WANT_TO_READ)
        .json(Method::Post, ALL, fixtures::SERIES_PAGE)
        .json(Method::Get, LIBRARIES, fixtures::LIBRARIES)
}

fn describe(component: &HomeComponent) -> (String, Vec<String>, Option<String>) {
    let HomeComponentValue::Scroller(entries, listing) = &component.value else {
        panic!("expected a scroller, got {:?}", component.value);
    };
    (
        component.title.clone().unwrap_or_default(),
        entries.iter().map(|manga| manga.title.clone()).collect(),
        listing.as_ref().map(|listing| listing.id.clone()),
    )
}

fn strings(titles: &[&str]) -> Vec<String> {
    titles.iter().map(|title| (*title).to_owned()).collect()
}

#[test]
fn home_lists_the_feeds_then_all_series() {
    let layout = home(&home_host()).unwrap();
    let sections: Vec<_> = layout.components.iter().take(5).map(describe).collect();
    let everything = strings(&[
        "Alpha Series",
        "Beta Series",
        "Delta Series",
        "Gamma Series",
        "Harbor Notes",
        "Pdf Sample",
    ]);

    assert_eq!(
        sections,
        [
            (
                "On deck".to_owned(),
                strings(&["Delta Series", "Beta Series", "Alpha Series"]),
                None
            ),
            (
                "Recently added".to_owned(),
                strings(&[
                    "Pdf Sample",
                    "Delta Series",
                    "Harbor Notes",
                    "Gamma Series",
                    "Beta Series",
                    "Alpha Series"
                ]),
                None
            ),
            (
                "Recently updated".to_owned(),
                strings(&[
                    "Pdf Sample",
                    "Harbor Notes",
                    "Delta Series",
                    "Gamma Series",
                    "Beta Series",
                    "Alpha Series"
                ]),
                None
            ),
            (
                "Want to read".to_owned(),
                strings(&["Beta Series", "Gamma Series"]),
                Some("want_to_read".to_owned())
            ),
            ("All series".to_owned(), everything, Some("all".to_owned())),
        ]
    );
}

#[test]
fn every_library_gets_a_section_linking_to_its_listing_when_there_are_several() {
    let host = home_host()
        .respond_to_body(
            Method::Post,
            &format!("{BASE}{ALL}"),
            r#""value":"1""#,
            200,
            r#"[{"id":1,"name":"Alpha Series","libraryId":1}]"#,
        )
        .respond_to_body(
            Method::Post,
            &format!("{BASE}{ALL}"),
            r#""value":"2""#,
            200,
            r#"[{"id":4,"name":"Harbor Notes","libraryId":2}]"#,
        )
        .respond_to_body(
            Method::Post,
            &format!("{BASE}{ALL}"),
            r#""value":"3""#,
            200,
            r#"[{"id":3,"name":"Gamma Series","libraryId":3}]"#,
        );
    let layout = home(&host).unwrap();
    let sections: Vec<_> = layout.components.iter().map(describe).collect();
    let libraries: Vec<_> = sections[5..]
        .iter()
        .map(|(title, entries, listing)| (title.as_str(), entries.clone(), listing.clone()))
        .collect();
    assert_eq!(
        libraries,
        [
            ("Books", strings(&["Harbor Notes"]), Some("2".to_owned())),
            ("Comics", strings(&["Gamma Series"]), Some("3".to_owned())),
            ("Manga", strings(&["Alpha Series"]), Some("1".to_owned())),
        ]
    );
}

#[test]
fn a_server_with_one_library_has_no_library_sections() {
    let host = home_host().json(
        Method::Get,
        LIBRARIES,
        r#"[{"id":1,"name":"Manga","type":0}]"#,
    );
    assert_eq!(home(&host).unwrap().components.len(), 5);
}

#[test]
fn sections_with_nothing_in_them_are_left_out() {
    let host = home_host()
        .json(Method::Post, ON_DECK, "[]")
        .json(Method::Post, WANTED, "[]")
        .json(Method::Post, UPDATED, "[]")
        .json(Method::Get, LIBRARIES, "[]");
    let titles: Vec<String> = home(&host)
        .unwrap()
        .components
        .iter()
        .map(|component| describe(component).0)
        .collect();
    assert_eq!(titles, ["Recently added", "All series"]);
}

#[test]
fn home_cards_point_at_series_with_server_relative_covers() {
    let layout = home(&home_host()).unwrap();
    let HomeComponentValue::Scroller(entries, _) = &layout.components[0].value else {
        panic!("expected a scroller");
    };
    let delta = &entries[0];
    assert_eq!(delta.key, "5");
    assert_eq!(
        delta.cover.as_deref(),
        Some("ito://com.atiinlabs.kavita/api/Image/series-cover?seriesId=5")
    );
    assert_eq!(
        delta.url.as_deref(),
        Some("https://kavita.test/library/1/series/5")
    );
}

#[test]
fn a_recently_updated_series_named_twice_is_one_card() {
    let host = home_host().json(
        Method::Post,
        UPDATED,
        r#"[{"seriesId":4,"seriesName":"Harbor Notes"},{"seriesId":4,"seriesName":"Harbor Notes"}]"#,
    );
    let layout = home(&host).unwrap();
    let (_, entries, _) = describe(&layout.components[2]);
    assert_eq!(entries, ["Harbor Notes"]);
}

fn the_notice(layout: &HomeLayout) -> (String, String) {
    let [component] = layout.components.as_slice() else {
        panic!(
            "expected exactly one component, got {}",
            layout.components.len()
        );
    };
    let HomeComponentValue::Scroller(entries, listing) = &component.value else {
        panic!("expected a scroller");
    };
    assert!(entries.is_empty() && listing.is_none());
    (
        component.title.clone().expect("a title"),
        component.subtitle.clone().expect("a subtitle"),
    )
}

#[test]
fn home_without_a_server_url_asks_for_one() {
    let host = FakeHost::new();
    assert_eq!(
        the_notice(&home(&host).unwrap()),
        (
            "Connect your Kavita server".to_owned(),
            "Tap the gear icon above and add your server URL and an API key (or username and password)."
                .to_owned()
        )
    );
    assert!(host.requests().is_empty());
}

#[test]
fn home_with_a_server_but_no_credentials_asks_for_them() {
    let host = FakeHost::new()
        .setting("server_url", BASE)
        .setting("username", "u");
    assert_eq!(
        the_notice(&home(&host).unwrap()).0,
        "Add your Kavita sign-in"
    );
    assert!(host.requests().is_empty());
}

#[test]
fn home_says_when_kavita_rejects_the_sign_in() {
    let host = FakeHost::configured()
        .respond(Method::Post, &format!("{BASE}{ON_DECK}"), 401, "")
        .respond(
            Method::Post,
            "https://kavita.test/api/Plugin/authenticate?apiKey=test-api-key&pluginName=Ito",
            401,
            "",
        );
    assert_eq!(
        the_notice(&home(&host).unwrap()),
        (
            "Kavita rejected the sign-in".to_owned(),
            "Check the API key or password in the plugin settings.".to_owned()
        )
    );
}

#[test]
fn a_section_that_fails_alone_says_why_and_the_others_still_load() {
    // Recently updated answers with a server error; everything else is fine.
    let host = home_host().respond(
        Method::Post,
        &format!("{BASE}{UPDATED}"),
        500,
        "stack trace",
    );
    let layout = home(&host).unwrap();
    let titles: Vec<String> = layout
        .components
        .iter()
        .map(|component| component.title.clone().unwrap_or_default())
        .collect();
    assert_eq!(
        titles[..5],
        [
            "On deck",
            "Recently added",
            "Recently updated",
            "Want to read",
            "All series"
        ]
    );
    let failed = &layout.components[2];
    let HomeComponentValue::Scroller(entries, listing) = &failed.value else {
        panic!("expected a scroller");
    };
    assert!(entries.is_empty() && listing.is_none());
    assert_eq!(
        failed.subtitle.as_deref(),
        Some("Kavita had a server error (HTTP 500). Try again later.")
    );
    assert!(!format!("{failed:?}").contains("stack trace"));
    // The sections around it are the real thing.
    assert!(!describe(&layout.components[0]).1.is_empty());
    assert!(!describe(&layout.components[4]).1.is_empty());
}

#[test]
fn a_section_that_answers_with_something_else_is_reported_as_unreadable_not_unreachable() {
    let host = home_host().respond(Method::Post, &format!("{BASE}{ADDED}"), 200, "<html>");
    let layout = home(&host).unwrap();
    assert_eq!(
        layout.components[1].title.as_deref(),
        Some("Recently added")
    );
    assert_eq!(
        layout.components[1].subtitle.as_deref(),
        Some(
            "Kavita sent a response Ito couldn't read. Check that the server URL points to Kavita."
        )
    );
    assert!(layout.components.len() > 2, "the other sections loaded");
}

#[test]
fn a_failing_library_list_leaves_the_rest_of_the_home() {
    let host = home_host().respond(Method::Get, &format!("{BASE}{LIBRARIES}"), 500, "");
    let layout = home(&host).unwrap();
    let last = layout.components.last().unwrap();
    assert_eq!(last.title.as_deref(), Some("Libraries"));
    assert_eq!(
        last.subtitle.as_deref(),
        Some("Kavita had a server error (HTTP 500). Try again later.")
    );
    assert_eq!(layout.components.len(), 6);
}

#[test]
fn an_unreachable_server_ends_the_home_at_the_first_section() {
    // Every section would wait for the same dead connection, so only one request is made.
    let host = FakeHost::configured().fail(Method::Post, &format!("{BASE}{ON_DECK}"));
    let layout = home(&host).unwrap();
    assert_eq!(layout.components.len(), 1);
    assert_eq!(
        layout.components[0].title.as_deref(),
        Some("Can't reach your Kavita server")
    );
    assert_eq!(host.requests().len(), 1);
}

#[test]
fn home_names_only_the_host_when_the_server_is_unreachable() {
    let host = FakeHost::new()
        .setting("server_url", "https://user:secret@kavita.test:5000/base?x=1")
        .setting("api_key", "k")
        .fail(
            Method::Post,
            "https://user:secret@kavita.test:5000/base?x=1/api/Series/on-deck?PageNumber=1&PageSize=20",
        );
    let (title, subtitle) = the_notice(&home(&host).unwrap());
    assert_eq!(title, "Can't reach your Kavita server");
    assert_eq!(
        subtitle,
        "Check that kavita.test:5000 is running and reachable from this device."
    );
}

#[test]
fn a_listing_pages_through_every_library_the_all_listing_and_want_to_read() {
    let paged = |id: &str| Listing {
        id: id.to_owned(),
        name: String::new(),
        kind: 0,
    };
    let host = FakeHost::configured()
        .paged(
            Method::Post,
            "/api/Series/all-v2?PageNumber=2&PageSize=20",
            fixtures::SERIES_PAGE,
            &pagination(2, 20, 45, 3),
        )
        .paged(
            Method::Post,
            "/api/want-to-read/v2?PageNumber=1&PageSize=20",
            fixtures::WANT_TO_READ,
            &pagination(1, 20, 2, 1),
        );
    let second = manga_list(&host, &paged("all"), 2).unwrap();
    assert!(second.has_next_page);
    assert_eq!(second.entries.len(), 6);

    let wanted = manga_list(&host, &paged("want_to_read"), 1).unwrap();
    assert!(!wanted.has_next_page);
    assert_eq!(wanted.entries[0].title, "Beta Series");

    let body: serde_json::Value =
        serde_json::from_slice(host.requests()[0].body.as_deref().unwrap()).unwrap();
    assert_eq!(body["statements"], json!([]));
    assert_eq!(
        body["sortOptions"],
        json!({ "sortField": 1, "isAscending": true })
    );
}

#[test]
fn a_library_listing_filters_by_that_library() {
    let host = FakeHost::configured().paged(
        Method::Post,
        "/api/Series/all-v2?PageNumber=1&PageSize=20",
        "[]",
        &pagination(1, 20, 0, 0),
    );
    let listing = Listing {
        id: "3".to_owned(),
        name: "Comics".to_owned(),
        kind: 0,
    };
    manga_list(&host, &listing, 1).unwrap();
    let body: serde_json::Value =
        serde_json::from_slice(host.requests()[0].body.as_deref().unwrap()).unwrap();
    assert_eq!(
        body["statements"],
        json!([{ "comparison": 0, "field": 19, "value": "3" }])
    );
}

#[test]
fn a_listing_id_that_is_not_a_library_is_refused_before_any_request() {
    let host = FakeHost::configured();
    for id in ["", "x", "-1", "1/2"] {
        let listing = Listing {
            id: id.to_owned(),
            name: String::new(),
            kind: 0,
        };
        assert!(manga_list(&host, &listing, 1).is_err(), "{id:?}");
    }
    assert!(host.requests().is_empty());
}

#[test]
fn search_matches_names_and_an_empty_query_lists_everything() {
    let host = FakeHost::configured().paged(
        Method::Post,
        "/api/Series/all-v2?PageNumber=1&PageSize=20",
        fixtures::SERIES_SEARCH_ALPHA,
        &pagination(1, 20, 1, 1),
    );
    let found = search(&host, "  alpha ", 1).unwrap();
    assert_eq!(found.entries.len(), 1);
    assert_eq!(found.entries[0].title, "Alpha Series");
    search(&host, "   ", 1).unwrap();

    let bodies: Vec<serde_json::Value> = host
        .requests()
        .iter()
        .map(|request| serde_json::from_slice(request.body.as_deref().unwrap()).unwrap())
        .collect();
    assert_eq!(
        bodies[0]["statements"],
        json!([{ "comparison": 7, "field": 1, "value": "alpha" }])
    );
    assert_eq!(bodies[1]["statements"], json!([]));
}

fn manga_named(key: &str) -> Manga {
    Manga {
        key: key.to_owned(),
        title: "old".to_owned(),
        authors: None,
        artist: None,
        description: None,
        tags: None,
        cover: None,
        url: None,
        status: Status::Unknown,
        content_rating: ito_rs::models::manga::ContentRating::Safe,
        nsfw: 0,
        viewer: ito_rs::models::manga::Viewer::Default,
        chapters: Some(vec![Chapter::new("keep", ContentKind::Images)]),
        catalog: None,
    }
}

#[test]
fn details_come_from_the_series_and_its_metadata_and_keep_the_chapters_ito_has() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Series/1", fixtures::SERIES_1)
        .json(
            Method::Get,
            "/api/Series/metadata?seriesId=1",
            fixtures::METADATA_1,
        );
    let manga = manga_update(&host, manga_named("1"), true, false).unwrap();
    assert_eq!(manga.title, "Alpha Series");
    assert_eq!(
        manga.description.as_deref(),
        Some("A detective returns to the harbor town she left behind.")
    );
    assert_eq!(manga.authors, Some(strings(&["Aiko Tanaka", "Ren Ito"])));
    assert_eq!(
        manga.tags,
        Some(strings(&["Drama", "Mystery", "Harbor", "Noir"]))
    );
    assert!(matches!(manga.status, Status::Ongoing));
    assert_eq!(manga.chapters.as_ref().map(Vec::len), Some(1));
}

#[test]
fn chapters_come_from_one_series_detail_request_newest_first() {
    let host = FakeHost::configured().json(
        Method::Get,
        "/api/Series/series-detail?seriesId=5",
        fixtures::DETAIL_5,
    );
    let manga = manga_update(&host, manga_named("5"), false, true).unwrap();
    assert_eq!(host.calls(), ["Get /api/Series/series-detail?seriesId=5"]);

    let chapters = manga.chapters.unwrap();
    let seen: Vec<_> = chapters
        .iter()
        .map(|c| (c.key.as_str(), c.chapter, c.volume, c.title.as_deref()))
        .collect();
    assert_eq!(
        seen,
        [
            ("13", Some(11.0), Some(2.0), None),
            ("12", Some(10.0), Some(2.0), None),
            ("14", Some(2.5), None, None),
            ("16", Some(2.0), None, None),
            ("15", Some(1.0), None, None),
            ("11", None, None, Some("Delta Series Extra Story")),
        ]
    );
    assert!(chapters.iter().all(|c| c.kind == ContentKind::Images));
}

#[test]
fn volume_files_are_chapters_titled_by_their_volume() {
    let host = FakeHost::configured().json(
        Method::Get,
        "/api/Series/series-detail?seriesId=1",
        fixtures::DETAIL_1,
    );
    let chapters = manga_update(&host, manga_named("1"), false, true)
        .unwrap()
        .chapters
        .unwrap();
    let seen: Vec<_> = chapters
        .iter()
        .map(|c| (c.key.as_str(), c.volume, c.chapter, c.title.as_deref()))
        .collect();
    assert_eq!(
        seen,
        [
            ("3", Some(3.0), None, Some("Volume 3")),
            ("2", Some(2.0), None, Some("Volume 2")),
            ("1", Some(1.0), None, Some("Volume 1")),
        ]
    );
}

#[test]
fn epub_volumes_use_the_text_reader_and_keep_their_own_titles() {
    let host = FakeHost::configured().json(
        Method::Get,
        "/api/Series/series-detail?seriesId=4",
        fixtures::DETAIL_4,
    );
    let chapters = manga_update(&host, manga_named("4"), false, true)
        .unwrap()
        .chapters
        .unwrap();
    assert_eq!(chapters.len(), 2);
    assert!(chapters.iter().all(|c| c.kind == ContentKind::Text));
    assert_eq!(chapters[1].title.as_deref(), Some("Harbor Notes: The Dawn"));
}

#[test]
fn nothing_is_requested_when_ito_needs_nothing() {
    let host = FakeHost::configured();
    manga_update(&host, manga_named("1"), false, false).unwrap();
    assert!(host.requests().is_empty());
}

#[test]
fn a_title_key_that_is_not_a_series_id_is_refused_before_any_request() {
    let host = FakeHost::configured();
    assert!(manga_update(&host, manga_named("../1"), true, true).is_err());
    assert!(host.requests().is_empty());
}

fn chapter(key: &str, kind: ContentKind) -> Chapter {
    Chapter::new(key, kind)
}

#[test]
fn image_chapters_list_one_locator_per_page_without_credentials() {
    let host = FakeHost::configured().json(
        Method::Get,
        "/api/Reader/chapter-info?chapterId=1",
        fixtures::CHAPTER_INFO_1,
    );
    let pages = page_list(&host, &chapter("1", ContentKind::Images)).unwrap();
    assert_eq!(pages.len(), 5);
    for (index, page) in pages.iter().enumerate() {
        assert_eq!(page.index, index as i32);
        let PageContent::Url(url) = &page.content else {
            panic!("expected an image page");
        };
        assert_eq!(
            url,
            &format!(
                "ito://com.atiinlabs.kavita/api/Reader/image?chapterId=1&page={index}&extractPdf=true"
            )
        );
        assert!(page.headers.is_none());
    }
}

#[test]
fn a_chapter_with_no_pages_is_an_error_not_an_empty_reader() {
    let host = FakeHost::configured().json(
        Method::Get,
        "/api/Reader/chapter-info?chapterId=1",
        r#"{"pages":0,"seriesId":1}"#,
    );
    assert_eq!(
        message(page_list(&host, &chapter("1", ContentKind::Images)).unwrap_err()),
        "Kavita reports no readable pages for this chapter."
    );
}

#[test]
fn text_chapters_read_every_spine_page_in_order_with_images_in_place() {
    let host = FakeHost::configured()
        .json(
            Method::Get,
            "/api/Reader/chapter-info?chapterId=18",
            r#"{"pages":2,"seriesId":4,"volumeId":15,"libraryId":2}"#,
        )
        .json(
            Method::Get,
            "/api/Book/18/book-page?page=0",
            fixtures::BOOK_PAGE_IMAGE,
        )
        .json(
            Method::Get,
            "/api/Book/18/book-page?page=1",
            "<div><p>The storm broke &amp; the boats strained.</p></div>",
        );
    let pages = page_list(&host, &chapter("18", ContentKind::Text)).unwrap();
    let content: Vec<String> = pages
        .iter()
        .map(|page| match &page.content {
            PageContent::Text(text) => format!("text: {text}"),
            PageContent::Url(url) => format!("image: {url}"),
            other => panic!("unexpected page content {other:?}"),
        })
        .collect();
    assert_eq!(
        content,
        [
            "text: Chapter 1",
            "text: Clouds gathered over the lighthouse.",
            "image: ito://com.atiinlabs.kavita/api/Book/18/book-resources?file=img%2Flighthouse.png",
            "text: A link to the next page.",
            "text: The storm broke & the boats strained.",
        ]
    );
    assert_eq!(
        pages.iter().map(|page| page.index).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4]
    );
    // The key Kavita wrote into the image URL went nowhere.
    assert!(!format!("{content:?}").contains(fixtures::SECRET_MARKER));
}

#[test]
fn an_epub_with_nothing_readable_is_an_error() {
    let host = FakeHost::configured()
        .json(
            Method::Get,
            "/api/Reader/chapter-info?chapterId=17",
            r#"{"pages":1,"seriesId":4}"#,
        )
        .json(Method::Get, "/api/Book/17/book-page?page=0", "<div> </div>");
    assert_eq!(
        message(page_list(&host, &chapter("17", ContentKind::Text)).unwrap_err()),
        "Kavita's EPUB contains no readable content."
    );
}

const DETAIL_ONE: &str = "/api/Series/series-detail?seriesId=1";

/// Series 1's detail with chapter 1 at `pages_read` of its five pages.
fn alpha_detail(pages_read: i64) -> String {
    let mut detail: serde_json::Value = serde_json::from_str(fixtures::DETAIL_1).unwrap();
    detail["volumes"][0]["chapters"][0]["pagesRead"] = json!(pages_read);
    detail.to_string()
}

#[test]
fn marking_a_chapter_read_checks_it_belongs_to_the_title_then_completes_it() {
    let host = FakeHost::configured()
        .json(Method::Get, DETAIL_ONE, &alpha_detail(2))
        .respond(
            Method::Post,
            &format!("{BASE}/api/Reader/mark-chapter-read"),
            200,
            "",
        );
    service::mark_chapter_read(&host, "1", "1").unwrap();
    let body: serde_json::Value =
        serde_json::from_slice(host.requests()[1].body.as_deref().unwrap()).unwrap();
    assert_eq!(body, json!({ "seriesId": 1, "chapterId": 1 }));
    // chapter-info would make Kavita extract the chapter's archive.
    assert_eq!(
        host.calls(),
        [
            "Get /api/Series/series-detail?seriesId=1",
            "Post /api/Reader/mark-chapter-read"
        ]
    );

    // A chapter of another series is never completed.
    let other = FakeHost::configured().json(
        Method::Get,
        "/api/Series/series-detail?seriesId=2",
        fixtures::DETAIL_6,
    );
    let error = service::mark_chapter_read(&other, "2", "1").unwrap_err();
    assert_eq!(
        message(error),
        "That chapter isn't part of this title on Kavita."
    );
    assert_eq!(other.calls(), ["Get /api/Series/series-detail?seriesId=2"]);
}

#[test]
fn a_replayed_mark_read_of_a_complete_chapter_writes_nothing() {
    // At-least-once delivery: Kavita would stamp it read again and report it to trackers again.
    let host = FakeHost::configured().json(Method::Get, DETAIL_ONE, &alpha_detail(5));
    service::mark_chapter_read(&host, "1", "1").unwrap();
    assert_eq!(host.calls(), ["Get /api/Series/series-detail?seriesId=1"]);
}

#[test]
fn test_connection_names_the_account_its_version_and_whether_it_administers() {
    let host = FakeHost::configured()
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_ADMIN)
        .json(Method::Get, LIBRARIES, fixtures::LIBRARIES)
        .json(
            Method::Get,
            "/api/Plugin/authkey-expires",
            r#"{"expiresAt":"2027-02-03T00:00:00Z"}"#,
        );
    assert_eq!(
        service::test_connection(&host).unwrap(),
        "Connected to Kavita 0.9.1.4 as admin. This account is an administrator. 3 libraries are available. The API key expires on 2027-02-03."
    );
}

#[test]
fn test_connection_explains_what_a_standard_or_read_only_account_cannot_do() {
    let standard = FakeHost::configured()
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(Method::Get, LIBRARIES, r#"[{"id":1,"name":"Manga"}]"#)
        .json(
            Method::Get,
            "/api/Plugin/authkey-expires",
            fixtures::AUTHKEY_EXPIRES,
        );
    assert_eq!(
        service::test_connection(&standard).unwrap(),
        "Connected to Kavita 0.9.1.4 as reader. This account is not an administrator, so server jobs are unavailable. 1 library is available."
    );

    let read_only = FakeHost::configured()
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READ_ONLY)
        .json(Method::Get, LIBRARIES, "[]")
        .respond(
            Method::Get,
            &format!("{BASE}/api/Plugin/authkey-expires"),
            404,
            "",
        );
    let text = service::test_connection(&read_only).unwrap();
    assert!(text.contains("is read-only"), "{text}");
    assert!(
        text.ends_with("No libraries are shared with this account."),
        "{text}"
    );
}

#[test]
fn test_connection_with_a_sign_in_checks_it_and_never_prints_a_secret() {
    let host = FakeHost::new()
        .setting("server_url", BASE)
        .setting("username", "reader")
        .setting("password", "an-example-password")
        .respond(
            Method::Post,
            &format!("{BASE}/api/Account/login"),
            200,
            r#"{"apiKey":"account-key"}"#,
        )
        .json(Method::Get, "/api/Account", fixtures::ACCOUNT_READER)
        .json(Method::Get, LIBRARIES, fixtures::LIBRARIES);
    let text = service::test_connection(&host).unwrap();
    assert!(
        text.starts_with("Connected to Kavita 0.9.1.4 as reader."),
        "{text}"
    );
    assert!(
        !text.contains("account-key") && !text.contains("Reader-Pass"),
        "{text}"
    );
}

#[test]
fn only_the_declared_settings_action_runs() {
    let host = FakeHost::configured();
    assert!(matches!(
        service::run_settings_action(&host, "wipe"),
        Err(ito_rs::Error::Unsupported)
    ));
    assert!(host.requests().is_empty());
}

#[test]
fn the_configured_server_is_the_only_image_origin() {
    let host = FakeHost::configured().setting("server_url", "https://proxy.test/kavita/");
    assert_eq!(
        service::image_origins(&host).unwrap(),
        ["https://proxy.test/kavita"]
    );
    let missing = FakeHost::new();
    assert!(service::image_origins(&missing).is_err());
}

#[test]
fn image_requests_for_foreign_paths_never_read_the_key() {
    let host = FakeHost::configured();
    assert!(service::image_request(&host, "api/Account").is_err());
    assert!(service::image(&host, "https://evil.test/x").is_err());
    let request = service::image_request(&host, "api/Image/series-cover?seriesId=2").unwrap();
    assert_eq!(
        request.url,
        "https://kavita.test/api/Image/series-cover?seriesId=2&apiKey=test-api-key"
    );
}

#[test]
fn a_pdf_is_read_as_images_because_kavita_renders_its_pages() {
    let host = FakeHost::configured().json(
        Method::Get,
        "/api/Series/series-detail?seriesId=6",
        fixtures::DETAIL_6,
    );
    let chapters = manga_update(&host, manga_named("6"), false, true)
        .unwrap()
        .chapters
        .unwrap();
    assert_eq!(chapters.len(), 1);
    assert_eq!(chapters[0].kind, ContentKind::Images);
    assert_eq!(chapters[0].title.as_deref(), Some("Volume 1"));
}
