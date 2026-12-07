//! One function per `MangaProvider` method, over [`Client`].

use std::collections::HashMap;

use ito_rs::models::manga::{Manga, PageResult};
use ito_rs::models::{Chapter, Listing, Page, PageContent, PluginImageRequest};
use serde::de::IgnoredAny;
use serde_json::json;

use crate::dto::{
    AuthCheckData, ChapterOwnerData, ChaptersData, DetailData, DetailNode, HistoryData,
    MarkReadData, OwnerChapter, PagesData, ProbeData, UpdatesData,
};
use crate::error::{Failure, NOT_MARKED_READ, Result};
use crate::gql::Client;
use crate::home::{FEED_PAGE, distinct_titles};
use crate::host::Host;
use crate::keys::{ChapterId, ListingId, MangaId, MediaKey, SourceListing, is_valid_locator};
use crate::mapping::{self, Needs, RefreshPlan};
use crate::queries;
use crate::search::{
    BrowseKind, Category, LibraryFilter, LibrarySort, browse, library_page, page_offset,
};
use crate::settings::{AuthMode, Config};

/// Chapters read per request.
const CHAPTER_PAGE: usize = 2000;

/// The settings action that checks the connection and sign-in without saving anything.
pub const TEST_CONNECTION: &str = "test_connection";

/// The first Suwayomi-Server release series this plugin was checked against.
const TESTED_MAJOR: u32 = 2;
const TESTED_MINOR: u32 = 4;

// ---- listings ------------------------------------------------------------------------------

/// A listing: the library or a category, the history, the updates or a source.
///
/// # Errors
/// [`Failure::InvalidLink`] for an id the plugin did not produce, or any failure of the
/// requests.
pub fn manga_list<H: Host>(host: &H, listing: &Listing, page: i32) -> Result<PageResult> {
    let id = ListingId::parse(&listing.id)?;
    let client = Client::connect(host)?;
    match id {
        ListingId::Library => library_listing(&client, Category::Any, page),
        ListingId::LibraryCategory(category) => {
            library_listing(&client, Category::One(category), page)
        }
        ListingId::LibraryNone => library_listing(&client, Category::None, page),
        ListingId::History => history(&client, page),
        ListingId::Updates => updates(&client, page),
        ListingId::Source { id, kind } => {
            let kind = match kind {
                SourceListing::Popular => BrowseKind::Popular,
                SourceListing::Latest => BrowseKind::Latest,
            };
            browse(&client, &id, kind, page, None, &[])
        }
    }
}

fn library_listing<H: Host>(
    client: &Client<'_, H>,
    category: Category,
    page: i32,
) -> Result<PageResult> {
    let filter = LibraryFilter {
        category,
        ..LibraryFilter::default()
    };
    library_page(client, &filter, LibrarySort::AddedNewest, page)
}

/// The titles read most recently: chapters by when they were read, one card per title.
fn history<H: Host>(client: &Client<'_, H>, page: i32) -> Result<PageResult> {
    let offset = page_offset(page, FEED_PAGE);
    let data: HistoryData = client.run(&queries::HISTORY.with(json!({
        "first": FEED_PAGE,
        "offset": offset,
    })))?;
    let shown = offset + data.chapters.nodes.len();
    Ok(PageResult {
        has_next_page: i64::try_from(shown).is_ok_and(|shown| shown < data.chapters.total_count),
        entries: distinct_titles(
            data.chapters
                .nodes
                .iter()
                .map(|chapter| &chapter.manga)
                .collect(),
        ),
    })
}

/// Titles with unread chapters, in the order their newest chapters were fetched.
fn updates<H: Host>(client: &Client<'_, H>, page: i32) -> Result<PageResult> {
    let offset = page_offset(page, FEED_PAGE);
    let data: UpdatesData = client.run(&queries::UPDATES.with(json!({
        "first": FEED_PAGE,
        "offset": offset,
    })))?;
    let shown = offset + data.chapters.nodes.len();
    Ok(PageResult {
        has_next_page: i64::try_from(shown).is_ok_and(|shown| shown < data.chapters.total_count),
        entries: distinct_titles(
            data.chapters
                .nodes
                .iter()
                .map(|chapter| &chapter.manga)
                .collect(),
        ),
    })
}

// ---- titles --------------------------------------------------------------------------------

/// The title `key` names, read from the server's database and checked to be the one the key
/// was made for.
fn read_detail<H: Host>(client: &Client<'_, H>, key: MediaKey) -> Result<DetailNode> {
    let data: DetailData =
        client.run(&queries::MANGA_DETAIL.with(json!({ "id": key.manga().get() })))?;
    key.verify(&data.manga.source_id, &data.manga.url)?;
    Ok(data.manga)
}

/// A title with its details and chapters, filled in as the app asks.
///
/// The server's own copy is read first. The source is only contacted when the server has no
/// details yet, or its chapter list is older than the "check for new chapters" setting.
///
/// # Errors
/// [`Failure::InvalidLink`] for a key the plugin did not produce, [`Failure::TitleNotFound`]
/// for a title that is not on this server, or any failure of the requests.
pub fn manga_update<H: Host>(
    host: &H,
    manga: &Manga,
    needs_details: bool,
    needs_chapters: bool,
) -> Result<Manga> {
    let key = MediaKey::parse(&manga.key)?;
    let client = Client::connect(host)?;
    let mut node = read_detail(&client, key)?;

    let plan = RefreshPlan::decide(
        &node,
        client.config().refresh,
        Needs {
            details: needs_details,
            chapters: needs_chapters,
        },
    );
    if plan.any() {
        let _: IgnoredAny = client.run(&queries::REFRESH_MANGA.with(json!({
            "input": {
                "id": key.manga().get(),
                "fetchManga": plan.fetch_manga,
                "fetchChapters": plan.fetch_chapters,
            }
        })))?;
        // The key was checked before the source was asked. A source that rewrites a title's
        // `url` does not make the title another one.
        let data: DetailData =
            client.run(&queries::MANGA_DETAIL.with(json!({ "id": key.manga().get() })))?;
        node = data.manga;
    }

    let mut entry = mapping::detail(&node, manga.key.clone());
    if needs_chapters {
        let (chapters, complete) = read_chapters(&client, key.manga())?;
        entry.chapters = Some(chapters);
        entry.catalog = Some(mapping::catalog(complete));
    }
    Ok(entry)
}

/// A title's chapters, newest first, from the database, and whether that is all of them.
///
/// Chapters are read in pages of [`CHAPTER_PAGE`]. Past the SDK's limit the newest are kept.
fn read_chapters<H: Host>(client: &Client<'_, H>, manga: MangaId) -> Result<(Vec<Chapter>, bool)> {
    let mut chapters: Vec<Chapter> = Vec::new();
    let total = loop {
        let data: ChaptersData = client.run(&queries::CHAPTERS.with(json!({
            "mangaId": manga.get(),
            "first": CHAPTER_PAGE,
            "offset": chapters.len(),
        })))?;
        let total = data.chapters.total_count;
        let received = data.chapters.nodes.len();
        chapters.extend(data.chapters.nodes.iter().map(mapping::chapter));
        let done = received < CHAPTER_PAGE
            || i64::try_from(chapters.len()).is_ok_and(|read| read >= total)
            || chapters.len() >= ito_rs::catalog::MAX_CHAPTERS;
        if done {
            break total;
        }
    };
    chapters.truncate(ito_rs::catalog::MAX_CHAPTERS);
    let complete = i64::try_from(chapters.len()).is_ok_and(|read| read >= total);
    Ok((chapters, complete))
}

/// The chapter's owner, checked to be the title `media` names, so a key from another server
/// cannot open or change a different chapter.
fn verified_chapter<H: Host>(
    client: &Client<'_, H>,
    media: MediaKey,
    chapter: ChapterId,
) -> Result<OwnerChapter> {
    let data: ChapterOwnerData =
        client.run(&queries::CHAPTER_OWNER.with(json!({ "id": chapter.get() })))?;
    let owner = data.chapter;
    if owner.manga_id != media.manga().get() {
        return Err(Failure::ChapterNotFound);
    }
    media.verify(&owner.manga.source_id, &owner.manga.url)?;
    Ok(owner)
}

/// The pages of a chapter, as locators for the native image fetch.
///
/// # Errors
/// [`Failure::InvalidLink`] for keys the plugin did not produce, [`Failure::ChapterNotFound`]
/// for a chapter the title does not have, or any failure of the requests.
pub fn page_list<H: Host>(host: &H, manga: &Manga, chapter: &Chapter) -> Result<Vec<Page>> {
    let media = MediaKey::parse(&manga.key)?;
    let chapter_id = ChapterId::parse(&chapter.key)?;
    let client = Client::connect(host)?;
    verified_chapter(&client, media, chapter_id)?;

    let mut input = json!({ "chapterId": chapter_id.get() });
    if let Some(format) = client.config().page_format.mime() {
        input["format"] = json!(format);
    }
    let data: PagesData = client.run(&queries::PAGES.with(json!({ "input": input })))?;
    if data.result.pages.is_empty() {
        return Err(Failure::NotApplied(
            "Suwayomi returned no pages for this chapter.",
        ));
    }
    data.result
        .pages
        .iter()
        .enumerate()
        .map(|(index, path)| {
            Ok(Page {
                index: i32::try_from(index).unwrap_or(i32::MAX),
                content: PageContent::Url(crate::keys::page_locator(path)?),
                has_description: false,
                description: None,
                headers: None,
            })
        })
        .collect()
}

/// Marks a chapter read on the server, unless it already is.
///
/// Completion only ever sets a chapter read. Other desired states use the separate sync path.
/// It never marks unread, changes the last page, or invokes server trackers.
///
/// # Errors
/// [`Failure::InvalidLink`], [`Failure::ChapterNotFound`] or [`Failure::TitleNotFound`] for
/// keys that do not match this server, [`Failure::NotApplied`] when the server acknowledges
/// the request without marking the chapter, or any failure of the requests.
pub fn mark_chapter_read<H: Host>(host: &H, media_key: &str, chapter_key: &str) -> Result<()> {
    let media = MediaKey::parse(media_key)?;
    let chapter = ChapterId::parse(chapter_key)?;
    let client = Client::connect(host)?;
    if verified_chapter(&client, media, chapter)?.is_read {
        return Ok(());
    }
    let data: MarkReadData = client.run(&queries::MARK_READ.with(json!({
        "input": { "id": chapter.get(), "patch": { "isRead": true } }
    })))?;
    if data.result.chapter.is_read {
        Ok(())
    } else {
        Err(Failure::NotApplied(NOT_MARKED_READ))
    }
}

// ---- images --------------------------------------------------------------------------------

/// The one origin native image fetches may go to: the configured server's.
///
/// # Errors
/// [`Failure::NotConfigured`] without a server.
pub fn image_origins<H: Host>(host: &H) -> Result<Vec<String>> {
    Ok(vec![Config::load(host)?.server.origin()])
}

/// A native image request with credentials reused within their host-clock validity window.
///
/// The locator is validated before any credential is attached, so the request can only go to
/// Suwayomi's own image endpoints.
///
/// # Errors
/// [`Failure::InvalidImagePath`] for any other path, or any failure to sign in.
pub fn image_request<H: Host>(host: &H, path: &str) -> Result<PluginImageRequest> {
    if !is_valid_locator(path) {
        return Err(Failure::InvalidImagePath);
    }
    let client = Client::connect(host)?;
    let headers = client.session().image_headers()?;
    Ok(PluginImageRequest {
        url: format!("{}/{path}", client.base()),
        headers: (!headers.is_empty()).then(|| headers.into_iter().collect::<HashMap<_, _>>()),
    })
}

// ---- settings actions ----------------------------------------------------------------------

/// Runs a settings action by id. An id the plugin never declared is not handled, so the host
/// cannot mistake it for a success, and nothing is requested.
///
/// # Errors
/// `Error::Unsupported` for an unknown id, or the action's failure.
pub fn run_settings_action<H: Host>(host: &H, action_id: &str) -> ito_rs::Result<String> {
    match action_id {
        TEST_CONNECTION => Ok(test_connection(host)?),
        _ => Err(ito_rs::Error::Unsupported),
    }
}

/// The server's version, as numbers.
fn parse_version(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.trim_start_matches('v').split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// "Test connection": the server's version, the sign-in, and whether the chosen sign-in mode
/// is the one the server uses. Nothing is stored.
///
/// # Errors
/// The failure that stopped the check, with the sentence for it.
pub fn test_connection<H: Host>(host: &H) -> Result<String> {
    let client = Client::connect_ephemeral(host)?;
    let chosen = client.config().access.mode();

    let probe: ProbeData = match client.run_anonymous(&queries::PROBE.with(json!({}))) {
        Ok(probe) => probe,
        // Basic authentication answers even the probe with a challenge.
        Err(Failure::Unauthorized) if chosen != AuthMode::BasicAuth => {
            return Err(mismatch(AuthMode::BasicAuth));
        }
        Err(Failure::Unauthorized) => client.run(&queries::PROBE.with(json!({})))?,
        Err(failure) => return Err(failure),
    };

    let check: AuthCheckData = match client.run(&queries::AUTH_CHECK.with(json!({}))) {
        Ok(check) => check,
        // A sign-in form or token request that finds nothing is another mode's endpoint.
        Err(Failure::HttpNotFound | Failure::Unreadable) if chosen != AuthMode::None => {
            return Err(Failure::Reported(
                "Check the Sign-in mode in settings: this server didn't accept it.".to_owned(),
            ));
        }
        Err(failure) => return Err(failure),
    };
    if let Some(actual) = AuthMode::from_server(&check.settings.auth_mode)
        && actual != chosen
    {
        return Err(mismatch(actual));
    }

    let version = probe.about.version;
    let mut sentence = format!(
        "Connected to Suwayomi-Server {version} ({}).",
        chosen.label()
    );
    if parse_version(&version).is_some_and(|found| found < (TESTED_MAJOR, TESTED_MINOR)) {
        sentence.push_str(
            " This plugin was checked with Suwayomi-Server 2.4, so some features may not work on this version.",
        );
    }
    Ok(sentence)
}

fn mismatch(actual: AuthMode) -> Failure {
    Failure::Reported(format!(
        "The server uses {}. Change Sign-in mode in settings.",
        actual.label()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Method;
    use crate::keys::media_key;
    use crate::testing::{
        FakeHost, GRAPHQL, PASSWORD, assert_not_in_urls, fixtures, fixtures::auth, message,
    };
    use ito_rs::models::manga::Status;

    const BETA: &str = "Synthetic Beta";

    fn beta_key() -> String {
        media_key(MangaId::new(2), "0", BETA)
    }

    fn md_key() -> String {
        media_key(
            MangaId::new(5),
            "2499283573021220255",
            "/manga/00000000-0000-4000-8000-000000000005",
        )
    }

    fn stub(key: &str) -> Manga {
        Manga {
            key: key.to_owned(),
            title: String::new(),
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
            chapters: None,
            catalog: None,
        }
    }

    fn chapter(key: &str) -> Chapter {
        Chapter::new(key, ito_rs::models::ContentKind::Images)
    }

    fn listing(id: &str) -> Listing {
        Listing {
            id: id.to_owned(),
            name: String::new(),
            kind: 0,
        }
    }

    // ---- listings -------------------------------------------------------------------------

    #[test]
    fn the_library_and_its_categories_are_listings() {
        let host = FakeHost::configured().graphql(&["query Library"], fixtures::LIBRARY_PAGE);
        let page = manga_list(&host, &listing("library"), 1).unwrap();
        assert_eq!(page.entries.len(), 3);
        assert!(!page.has_next_page);
        let filter = &host.graphql_bodies()[0]["variables"]["filter"];
        assert_eq!(*filter, json!({ "inLibrary": { "equalTo": true } }));

        let host = FakeHost::configured().graphql(&["query Library"], fixtures::LIBRARY_CATEGORY);
        manga_list(&host, &listing("library:cat:1"), 1).unwrap();
        assert_eq!(
            host.graphql_bodies()[0]["variables"]["filter"]["categoryId"],
            json!({ "equalTo": 1 })
        );

        let host =
            FakeHost::configured().graphql(&["query Library"], fixtures::LIBRARY_UNCATEGORISED);
        let page = manga_list(&host, &listing("library:none"), 1).unwrap();
        assert_eq!(page.entries[0].title, "Synthetic Gamma (Completed)");
        assert_eq!(
            host.graphql_bodies()[0]["variables"]["filter"]["categoryId"],
            json!({ "isNull": true })
        );
    }

    #[test]
    fn history_lists_each_title_once() {
        let host = FakeHost::configured().graphql(&["query History"], fixtures::HISTORY_PAGE);
        let page = manga_list(&host, &listing("history"), 1).unwrap();
        assert_eq!(page.entries.len(), 1, "three chapters of one title");
        assert!(!page.has_next_page);
    }

    #[test]
    fn updates_and_history_page_by_fifty_chapters() {
        let paged = fixtures::UPDATES_PAGE.replace("\"totalCount\":7", "\"totalCount\":500");
        let host = FakeHost::configured().graphql(&["query Updates"], &paged);
        let page = manga_list(&host, &listing("updates"), 2).unwrap();
        assert!(page.has_next_page);
        assert_eq!(host.graphql_bodies()[0]["variables"]["offset"], 50);
        assert_eq!(page.entries.len(), 3, "Alpha, Beta and Gamma");
    }

    #[test]
    fn a_source_listing_pages_by_the_servers_has_next_page() {
        let host =
            FakeHost::configured().graphql(&["mutation Browse"], fixtures::BROWSE_MD_POPULAR_P2);
        let page = manga_list(&host, &listing("src:2499283573021220255:popular"), 2).unwrap();
        assert_eq!(page.entries.len(), 20);
        assert!(page.has_next_page);
        assert_eq!(
            host.graphql_bodies()[0]["variables"]["input"],
            json!({ "source": "2499283573021220255", "type": "POPULAR", "page": 2 })
        );

        let host =
            FakeHost::configured().graphql(&["mutation Browse"], fixtures::BROWSE_LOCAL_LATEST);
        let page = manga_list(&host, &listing("src:0:latest"), 1).unwrap();
        assert!(!page.has_next_page, "the Local source reports no next page");
        assert_eq!(
            host.graphql_bodies()[0]["variables"]["input"]["type"],
            "LATEST"
        );
    }

    #[test]
    fn an_invalid_listing_is_refused_before_any_request() {
        let host = FakeHost::configured();
        assert_eq!(
            message(manga_list(&host, &listing("src:x:popular"), 1).unwrap_err()),
            crate::error::INVALID_LINK
        );
        assert!(host.requests().is_empty());
    }

    // ---- details --------------------------------------------------------------------------

    #[test]
    fn a_title_that_is_up_to_date_is_read_without_contacting_the_source() {
        let host = FakeHost::configured()
            .setting("chapter_refresh", "never")
            .graphql(&["query MangaDetail"], fixtures::DETAIL_MD)
            .graphql(&["query Chapters"], fixtures::CHAPTERS_MD);
        let entry = manga_update(&host, &stub(&md_key()), true, true).unwrap();
        assert_eq!(host.operations(), ["query MangaDetail", "query Chapters"]);
        assert_eq!(entry.key, md_key());
        assert_eq!(entry.title, "Sample Title 5");
        let chapters = entry.chapters.unwrap();
        assert_eq!(chapters.len(), 8);
        assert_eq!(chapters[0].chapter, Some(8.0), "newest first");
        let catalog = entry.catalog.unwrap();
        assert!(matches!(
            catalog.completeness,
            ito_rs::models::CatalogCompleteness::Complete
        ));
    }

    #[test]
    fn a_new_title_is_refreshed_then_read_back() {
        let host = FakeHost::configured()
            .graphql(
                &["query MangaDetail"],
                fixtures::DETAIL_MD_UNINITIALIZED.replace("\"id\":7", "\"id\":5"),
            )
            .graphql(&["query MangaDetail"], fixtures::DETAIL_MD)
            .graphql(&["mutation RefreshManga"], fixtures::REFRESH)
            .graphql(&["query Chapters"], fixtures::CHAPTERS_MD);
        // The uninitialized fixture's url is another title's, so build its key from it.
        let uninitialized: serde_json::Value =
            serde_json::from_str(fixtures::DETAIL_MD_UNINITIALIZED).unwrap();
        let url = uninitialized["data"]["manga"]["url"].as_str().unwrap();
        let source = uninitialized["data"]["manga"]["sourceId"].as_str().unwrap();
        let key = media_key(MangaId::new(5), source, url);
        let entry = manga_update(&host, &stub(&key), true, true).unwrap();
        assert_eq!(
            host.operations(),
            [
                "query MangaDetail",
                "mutation RefreshManga",
                "query MangaDetail",
                "query Chapters"
            ]
        );
        let input = &host.graphql_bodies()[1]["variables"]["input"];
        assert_eq!(
            *input,
            json!({ "id": 5, "fetchManga": true, "fetchChapters": true })
        );
        assert_eq!(
            entry.key, key,
            "the entry keeps the key the app asked about"
        );
        assert!(entry.description.is_some());
    }

    #[test]
    fn a_stale_chapter_list_is_refreshed_by_the_servers_age() {
        let mut detail: serde_json::Value = serde_json::from_str(fixtures::DETAIL_MD).unwrap();
        detail["data"]["manga"]["chaptersAge"] = json!("7200");
        let stale = detail.to_string();
        let host = FakeHost::configured()
            .setting("chapter_refresh", "1h")
            .graphql(&["query MangaDetail"], stale)
            .graphql(&["mutation RefreshManga"], fixtures::REFRESH)
            .graphql(&["query Chapters"], fixtures::CHAPTERS_MD);
        manga_update(&host, &stub(&md_key()), false, true).unwrap();
        let input = host
            .graphql_bodies()
            .iter()
            .find(|b| b["variables"]["input"].is_object())
            .unwrap()["variables"]["input"]
            .clone();
        assert_eq!(
            input,
            json!({ "id": 5, "fetchManga": false, "fetchChapters": true })
        );
    }

    #[test]
    fn details_alone_do_not_read_chapters() {
        let host = FakeHost::configured().graphql(&["query MangaDetail"], fixtures::DETAIL_MD);
        let entry = manga_update(&host, &stub(&md_key()), true, false).unwrap();
        assert!(entry.chapters.is_none() && entry.catalog.is_none());
        assert_eq!(host.operations(), ["query MangaDetail"]);
    }

    #[test]
    fn a_key_from_another_server_is_a_missing_title() {
        let other = media_key(
            MangaId::new(5),
            "2499283573021220255",
            "/manga/someone-elses",
        );
        let host = FakeHost::configured().graphql(&["query MangaDetail"], fixtures::DETAIL_MD);
        let failure = manga_update(&host, &stub(&other), true, true).unwrap_err();
        assert_eq!(message(failure), crate::error::TITLE_NOT_FOUND);
        assert_eq!(
            host.operations(),
            ["query MangaDetail"],
            "nothing was refreshed"
        );
    }

    #[test]
    fn a_title_the_server_does_not_have_is_not_found() {
        let host =
            FakeHost::configured().graphql(&["query MangaDetail"], fixtures::ERR_MANGA_MISSING);
        let failure = manga_update(&host, &stub(&beta_key()), true, true).unwrap_err();
        assert_eq!(message(failure), crate::error::TITLE_NOT_FOUND);
    }

    #[test]
    fn a_malformed_key_is_refused_before_any_request() {
        let host = FakeHost::configured();
        assert!(manga_update(&host, &stub("not-a-key"), true, true).is_err());
        assert!(host.requests().is_empty());
    }

    #[test]
    fn a_title_with_no_chapters_has_an_empty_complete_list() {
        let empty = r#"{"data":{"chapters":{"totalCount":0,"nodes":[]}}}"#;
        let host = FakeHost::configured()
            .setting("chapter_refresh", "never")
            .graphql(&["query MangaDetail"], fixtures::DETAIL_MD)
            .graphql(&["query Chapters"], empty);
        let entry = manga_update(&host, &stub(&md_key()), true, true).unwrap();
        assert_eq!(entry.chapters.unwrap().len(), 0);
    }

    #[test]
    fn chapters_are_read_in_pages_and_capped_at_the_sdk_limit() {
        let page = |from: i64, count: i64, total: i64| -> String {
            let nodes: Vec<String> = (from..from + count)
                .map(|n| {
                    format!(
                        r#"{{"id":{n},"name":"Ch {n}","chapterNumber":{n}.0,"scanlator":null,"uploadDate":"1","sourceOrder":{n},"url":"u"}}"#
                    )
                })
                .collect();
            format!(
                r#"{{"data":{{"chapters":{{"totalCount":{total},"nodes":[{}]}}}}}}"#,
                nodes.join(",")
            )
        };
        let total = 20_500;
        let mut host = FakeHost::configured()
            .setting("chapter_refresh", "never")
            .graphql(&["query MangaDetail"], fixtures::DETAIL_MD);
        for index in 0..10 {
            let offset = format!("\"offset\":{}", index * 2000);
            host = host.graphql(
                &["query Chapters", &offset],
                page(i64::from(index) * 2000 + 1, 2000, total),
            );
        }
        let entry = manga_update(&host, &stub(&md_key()), true, true).unwrap();
        assert_eq!(entry.chapters.as_ref().unwrap().len(), 20_000);
        assert!(matches!(
            entry.catalog.unwrap().completeness,
            ito_rs::models::CatalogCompleteness::Partial
        ));
        let chapter_requests = host
            .operations()
            .iter()
            .filter(|op| *op == "query Chapters")
            .count();
        assert_eq!(chapter_requests, 10);
    }

    // ---- pages ----------------------------------------------------------------------------

    fn page_host() -> FakeHost {
        FakeHost::configured().graphql(&["query ChapterOwner"], fixtures::CHAPTER_OWNER_READ)
    }

    #[test]
    fn pages_are_the_servers_paths_verbatim_as_locators() {
        let host = page_host().graphql(&["mutation Pages"], fixtures::PAGES_LOCAL);
        let pages = page_list(&host, &stub(&beta_key()), &chapter("4")).unwrap();
        let urls: Vec<String> = pages
            .iter()
            .map(|page| match &page.content {
                PageContent::Url(url) => url.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            urls,
            [
                "ito://com.atiinlabs.suwayomi/api/v1/manga/2/chapter/1/page/0",
                "ito://com.atiinlabs.suwayomi/api/v1/manga/2/chapter/1/page/1",
            ]
        );
        assert_eq!(pages.iter().map(|p| p.index).collect::<Vec<_>>(), [0, 1]);
        assert!(pages.iter().all(|p| p.headers.is_none()));
        assert_eq!(host.operations(), ["query ChapterOwner", "mutation Pages"]);
        assert_eq!(
            host.graphql_bodies()[1]["variables"]["input"],
            json!({ "chapterId": 4 })
        );
    }

    #[test]
    fn a_page_format_is_asked_of_the_server_and_its_query_kept() {
        let host = page_host()
            .setting("page_format", "webp")
            .graphql(&["mutation Pages"], fixtures::PAGES_LOCAL_WEBP);
        let pages = page_list(&host, &stub(&beta_key()), &chapter("4")).unwrap();
        assert_eq!(
            host.graphql_bodies()[1]["variables"]["input"],
            json!({ "chapterId": 4, "format": "image/webp" })
        );
        let PageContent::Url(url) = &pages[1].content else {
            panic!()
        };
        assert!(url.ends_with("/page/1?format=image%2Fwebp"), "{url}");
    }

    #[test]
    fn a_chapter_of_another_title_is_not_opened() {
        let host = page_host();
        let other = media_key(MangaId::new(9), "0", BETA);
        let failure = page_list(&host, &stub(&other), &chapter("4")).unwrap_err();
        assert_eq!(message(failure), crate::error::CHAPTER_NOT_FOUND);
        assert_eq!(host.operations(), ["query ChapterOwner"]);

        let wrong_title = media_key(MangaId::new(2), "0", "Synthetic Other");
        let failure = page_list(&page_host(), &stub(&wrong_title), &chapter("4")).unwrap_err();
        assert_eq!(message(failure), crate::error::TITLE_NOT_FOUND);
    }

    #[test]
    fn a_chapter_the_server_lost_is_not_found() {
        let host =
            FakeHost::configured().graphql(&["query ChapterOwner"], fixtures::ERR_CHAPTER_MISSING);
        let failure = page_list(&host, &stub(&beta_key()), &chapter("999999")).unwrap_err();
        assert_eq!(message(failure), crate::error::CHAPTER_NOT_FOUND);
    }

    #[test]
    fn a_chapter_without_pages_is_an_error_not_an_empty_reader() {
        let none = r#"{"data":{"fetchChapterPages":{"pages":[]}}}"#;
        let host = page_host().graphql(&["mutation Pages"], none);
        assert!(page_list(&host, &stub(&beta_key()), &chapter("4")).is_err());
    }

    #[test]
    fn a_path_of_another_shape_from_the_server_is_unreadable() {
        let odd = r#"{"data":{"fetchChapterPages":{"pages":["/somewhere/else/0"]}}}"#;
        let host = page_host().graphql(&["mutation Pages"], odd);
        let failure = page_list(&host, &stub(&beta_key()), &chapter("4")).unwrap_err();
        assert_eq!(message(failure), crate::error::UNREADABLE);
    }

    // ---- mark read ------------------------------------------------------------------------

    #[test]
    fn marking_an_unread_chapter_sends_one_is_read_patch() {
        let host = FakeHost::configured()
            .graphql(&["query ChapterOwner"], fixtures::CHAPTER_OWNER_UNREAD)
            .graphql(&["mutation MarkRead"], fixtures::MARK_READ_OK);
        mark_chapter_read(&host, &beta_key(), "3").unwrap();
        assert_eq!(
            host.operations(),
            ["query ChapterOwner", "mutation MarkRead"]
        );
        assert_eq!(
            host.graphql_bodies()[1]["variables"],
            json!({ "input": { "id": 3, "patch": { "isRead": true } } })
        );
    }

    #[test]
    fn an_already_read_chapter_sends_no_mutation() {
        let host =
            FakeHost::configured().graphql(&["query ChapterOwner"], fixtures::CHAPTER_OWNER_READ);
        mark_chapter_read(&host, &beta_key(), "4").unwrap();
        mark_chapter_read(&host, &beta_key(), "4").unwrap();
        assert_eq!(
            host.operations(),
            ["query ChapterOwner", "query ChapterOwner"]
        );
    }

    #[test]
    fn a_chapter_of_another_title_is_never_marked() {
        let host =
            FakeHost::configured().graphql(&["query ChapterOwner"], fixtures::CHAPTER_OWNER_UNREAD);
        let other = media_key(MangaId::new(1), "0", "Synthetic Alpha");
        assert!(mark_chapter_read(&host, &other, "3").is_err());
        let signature = media_key(MangaId::new(2), "0", "Synthetic Other");
        assert!(mark_chapter_read(&host, &signature, "3").is_err());
        assert!(host.operations().iter().all(|op| op != "mutation MarkRead"));
    }

    #[test]
    fn a_mutation_that_leaves_the_chapter_unread_is_not_a_success() {
        let unchanged = fixtures::MARK_READ_OK.replace("\"isRead\":true", "\"isRead\":false");
        let host = FakeHost::configured()
            .graphql(&["query ChapterOwner"], fixtures::CHAPTER_OWNER_UNREAD)
            .graphql(&["mutation MarkRead"], unchanged);
        assert_eq!(
            message(mark_chapter_read(&host, &beta_key(), "3").unwrap_err()),
            NOT_MARKED_READ
        );
    }

    #[test]
    fn marking_read_with_malformed_keys_asks_nothing() {
        let host = FakeHost::configured();
        assert!(mark_chapter_read(&host, "x", "3").is_err());
        assert!(mark_chapter_read(&host, &beta_key(), "../3").is_err());
        assert!(host.requests().is_empty());
    }

    #[test]
    fn marking_read_works_with_a_sandboxes_discarded_writes() {
        // The completion sandbox keeps nothing the plugin stores, so a token minted during the
        // call is not there for the next one; the call must not depend on it.
        let host = FakeHost::signed_in("ui_login")
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .graphql(&["query ChapterOwner"], fixtures::CHAPTER_OWNER_UNREAD)
            .graphql(&["mutation MarkRead"], fixtures::MARK_READ_OK);
        mark_chapter_read(&host, &beta_key(), "3").unwrap();
        assert_eq!(
            host.operations(),
            ["mutation Login", "query ChapterOwner", "mutation MarkRead"]
        );
    }

    // ---- images ---------------------------------------------------------------------------

    #[test]
    fn the_image_origin_is_the_configured_servers_without_its_path() {
        let host = FakeHost::new().setting("server_url", "https://example.com:8443/suwayomi/");
        assert_eq!(image_origins(&host).unwrap(), ["https://example.com:8443"]);
        assert_eq!(
            message(image_origins(&FakeHost::new()).unwrap_err()),
            crate::error::NOT_CONFIGURED
        );
    }

    #[test]
    fn an_image_request_is_the_server_url_and_the_locator_path() {
        let host = FakeHost::configured();
        let request = image_request(&host, "api/v1/manga/5/thumbnail?v=1796469532").unwrap();
        assert_eq!(
            request.url,
            "http://suwayomi.test:4567/api/v1/manga/5/thumbnail?v=1796469532"
        );
        assert_eq!(request.headers, None, "no sign-in, no headers");
        assert!(host.requests().is_empty());
    }

    #[test]
    fn an_image_request_keeps_a_reverse_proxy_prefix() {
        let host = FakeHost::new().setting("server_url", "https://example.com/suwayomi");
        let request = image_request(&host, "api/v1/manga/1/chapter/3/page/0").unwrap();
        assert_eq!(
            request.url,
            "https://example.com/suwayomi/api/v1/manga/1/chapter/3/page/0"
        );
    }

    #[test]
    fn an_image_request_carries_the_credentials_of_each_mode() {
        let path = "api/v1/manga/1/thumbnail";

        let basic = FakeHost::signed_in("basic_auth");
        let headers = image_request(&basic, path).unwrap().headers.unwrap();
        assert!(headers["Authorization"].starts_with("Basic "));

        let ui = FakeHost::signed_in("ui_login").exchange(
            Method::Post,
            GRAPHQL,
            &["mutation Login"],
            auth::UI_LOGIN,
        );
        let headers = image_request(&ui, path).unwrap().headers.unwrap();
        assert!(headers["Authorization"].starts_with("Bearer "));

        let simple = FakeHost::signed_in("simple_login")
            .exchange(
                Method::Get,
                "http://suwayomi.test:4567/login.html",
                &[],
                auth::SIMPLE_LOGIN_PAGE,
            )
            .exchange(
                Method::Post,
                "http://suwayomi.test:4567/login.html?redirect=%2F",
                &[],
                auth::SIMPLE_LOGIN_ACCEPTED,
            )
            .exchange(
                Method::Post,
                GRAPHQL,
                &["query AuthCheck"],
                auth::SIMPLE_AUTHORIZED,
            );
        let headers = image_request(&simple, path).unwrap().headers.unwrap();
        assert_eq!(
            headers["Cookie"],
            "JSESSIONID=node01a2b3c4d5e6f7g8h9i0j1k2l3m.node0"
        );

        for host in [&basic, &ui, &simple] {
            assert_not_in_urls(host, &[PASSWORD]);
        }
    }

    #[test]
    fn locators_outside_the_two_shapes_are_refused_without_a_request() {
        let host = FakeHost::signed_in("basic_auth");
        for bad in [
            "https://evil.test/api/v1/manga/1/thumbnail",
            "api/v1/../../etc/passwd",
            "api/v1/manga/1/thumbnail?token=abc",
            "api/v1/extension/icon/x",
            "",
        ] {
            assert_eq!(
                message(image_request(&host, bad).unwrap_err()),
                crate::error::IMAGE_PATH,
                "{bad:?}"
            );
        }
        assert!(host.requests().is_empty());
    }

    // ---- settings actions -----------------------------------------------------------------

    fn probe_then_check(host: FakeHost, auth_check: &str) -> FakeHost {
        host.graphql(&["query Probe"], fixtures::PROBE)
            .graphql(&["query AuthCheck"], auth_check)
    }

    #[test]
    fn test_connection_reports_the_version_and_mode() {
        let host = probe_then_check(
            FakeHost::configured(),
            r#"{"data":{"settings":{"authMode":"NONE"}}}"#,
        );
        assert_eq!(
            run_settings_action(&host, TEST_CONNECTION).unwrap(),
            "Connected to Suwayomi-Server v2.4.2373 (None)."
        );
        assert!(host.secret_writes().is_empty());
    }

    #[test]
    fn test_connection_signs_in_without_storing_anything() {
        let host = probe_then_check(
            FakeHost::signed_in("ui_login").exchange(
                Method::Post,
                GRAPHQL,
                &["mutation Login"],
                auth::UI_LOGIN,
            ),
            r#"{"data":{"settings":{"authMode":"UI_LOGIN"}}}"#,
        );
        let sentence = run_settings_action(&host, TEST_CONNECTION).unwrap();
        assert_eq!(
            sentence,
            "Connected to Suwayomi-Server v2.4.2373 (UI login)."
        );
        assert!(host.secret_writes().is_empty());
        assert!(host.stored("token.refresh").is_none());
        assert_not_in_urls(&host, &[PASSWORD]);
    }

    #[test]
    fn test_connection_warns_about_an_older_server() {
        let old = fixtures::PROBE.replace("v2.4.2373", "v2.3.1700");
        let host = FakeHost::configured()
            .graphql(&["query Probe"], old)
            .graphql(
                &["query AuthCheck"],
                r#"{"data":{"settings":{"authMode":"NONE"}}}"#,
            );
        let sentence = test_connection(&host).unwrap();
        assert!(
            sentence.starts_with("Connected to Suwayomi-Server v2.3.1700 (None)."),
            "{sentence}"
        );
        assert!(sentence.contains("2.4"), "{sentence}");
    }

    #[test]
    fn test_connection_names_a_mode_mismatch() {
        let host = probe_then_check(
            FakeHost::signed_in("basic_auth"),
            r#"{"data":{"settings":{"authMode":"NONE"}}}"#,
        );
        assert_eq!(
            message(test_connection(&host).unwrap_err()),
            "The server uses None. Change Sign-in mode in settings."
        );
    }

    #[test]
    fn test_connection_recognises_a_basic_auth_server_chosen_as_none() {
        let host = FakeHost::configured().exchange(
            Method::Post,
            GRAPHQL,
            &["query Probe"],
            auth::BASIC_UNAUTHORIZED,
        );
        assert_eq!(
            message(test_connection(&host).unwrap_err()),
            "The server uses Basic authentication. Change Sign-in mode in settings."
        );
    }

    #[test]
    fn test_connection_says_when_a_login_is_required_and_none_is_chosen() {
        let host = FakeHost::configured()
            .graphql(&["query Probe"], fixtures::PROBE)
            .exchange(
                Method::Post,
                GRAPHQL,
                &["query AuthCheck"],
                auth::SIMPLE_UNAUTHORIZED,
            );
        assert_eq!(
            message(test_connection(&host).unwrap_err()),
            crate::error::REQUIRES_LOGIN
        );
    }

    #[test]
    fn test_connection_reports_rejected_credentials_and_an_unreachable_server() {
        let host = FakeHost::signed_in("ui_login")
            .graphql(&["query Probe"], fixtures::PROBE)
            .exchange(
                Method::Post,
                GRAPHQL,
                &["mutation Login"],
                auth::UI_LOGIN_REJECTED,
            );
        assert_eq!(
            message(test_connection(&host).unwrap_err()),
            crate::error::LOGIN_REJECTED
        );

        let down = FakeHost::configured().fail(Method::Post, GRAPHQL, &["query Probe"]);
        assert_eq!(
            message(test_connection(&down).unwrap_err()),
            crate::error::UNREACHABLE
        );

        assert_eq!(
            message(test_connection(&FakeHost::new()).unwrap_err()),
            crate::error::NOT_CONFIGURED
        );
    }

    #[test]
    fn test_connection_points_at_the_mode_when_a_form_endpoint_is_missing() {
        let host = FakeHost::signed_in("simple_login")
            .graphql(&["query Probe"], fixtures::PROBE)
            .respond(
                Method::Get,
                "http://suwayomi.test:4567/login.html",
                &[],
                404,
                "Not Found",
            );
        let sentence = message(test_connection(&host).unwrap_err());
        assert!(sentence.contains("Sign-in mode"), "{sentence}");
    }

    #[test]
    fn an_undeclared_action_is_unsupported_and_asks_nothing() {
        let host = FakeHost::configured();
        assert!(matches!(
            run_settings_action(&host, "format_server"),
            Err(ito_rs::Error::Unsupported)
        ));
        assert!(host.requests().is_empty());
    }

    #[test]
    fn versions_are_read_as_major_and_minor() {
        assert_eq!(parse_version("v2.4.2373"), Some((2, 4)));
        assert_eq!(parse_version("2.10.1"), Some((2, 10)));
        assert_eq!(parse_version("preview"), None);
    }

    #[test]
    fn test_connection_checks_basic_auth_against_the_servers_own_answer() {
        let host = FakeHost::signed_in("basic_auth")
            .exchange(
                Method::Post,
                GRAPHQL,
                &["query Probe"],
                auth::BASIC_UNAUTHORIZED,
            )
            .graphql(&["query Probe"], fixtures::PROBE)
            .exchange(
                Method::Post,
                GRAPHQL,
                &["query AuthCheck"],
                auth::BASIC_AUTHORIZED,
            );
        assert_eq!(
            test_connection(&host).unwrap(),
            "Connected to Suwayomi-Server v2.4.2373 (Basic authentication)."
        );
        let requests = host.requests();
        assert!(crate::testing::header(&requests[0], "Authorization").is_none());
        assert!(crate::testing::header(&requests[1], "Authorization").is_some());
    }

    #[test]
    fn test_connection_checks_a_ui_login_server_after_signing_in() {
        let host = FakeHost::signed_in("ui_login")
            .graphql(&["query Probe"], fixtures::PROBE)
            .exchange(Method::Post, GRAPHQL, &["mutation Login"], auth::UI_LOGIN)
            .exchange(
                Method::Post,
                GRAPHQL,
                &["query AuthCheck"],
                auth::UI_AUTHORIZED,
            );
        assert_eq!(
            test_connection(&host).unwrap(),
            "Connected to Suwayomi-Server v2.4.2373 (UI login)."
        );
    }

    #[test]
    fn a_chapter_another_client_marked_read_meanwhile_is_still_a_success() {
        let host = FakeHost::configured()
            .graphql(&["query ChapterOwner"], fixtures::CHAPTER_OWNER_UNREAD)
            .graphql(&["mutation MarkRead"], fixtures::MARK_READ_ALREADY);
        mark_chapter_read(&host, &beta_key(), "3").unwrap();
    }
}
