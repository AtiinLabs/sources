//! Suwayomi's titles and chapters as Ito's.

use ito_rs::models::manga::{ContentRating, Manga, Status, Viewer};
use ito_rs::models::shelf::ShelfUpdate;
use ito_rs::models::{CatalogCompleteness, CatalogScope};
use ito_rs::models::{Chapter, ChapterCatalog, ContentKind, Scanlator};

use crate::dto::{ChapterNode, ContentWarning, DetailNode, MangaNode, MangaStatus, UpdateChapter};
use crate::keys::{ChapterId, MangaId, cover_locator, media_key};
use crate::settings::RefreshPolicy;

/// The id Ito knows the plugin by. `ito://<id>/…` image locators are routed to the plugin
/// whose manifest has this id.
pub const PLUGIN_ID: &str = "com.atiinlabs.suwayomi";

/// The prefix of the pseudo-tags some sources put in a title's genres.
const CONTENT_RATING_TAG: &str = "Content rating:";

/// The longest chapter title, in bytes (the SDK's limit).
const MAX_TITLE_BYTES: usize = 1024;
/// The longest scanlator name, in bytes (the SDK's limit).
const MAX_SCANLATOR_BYTES: usize = 256;

/// Cuts `text` to at most `max` bytes at a character boundary.
pub fn truncate(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub fn status(status: MangaStatus) -> Status {
    match status {
        MangaStatus::Ongoing => Status::Ongoing,
        MangaStatus::Completed | MangaStatus::PublishingFinished => Status::Completed,
        MangaStatus::Cancelled => Status::Cancelled,
        MangaStatus::OnHiatus => Status::Hiatus,
        // "Licensed" says who holds the rights, not how far the series is.
        MangaStatus::Licensed | MangaStatus::Unknown => Status::Unknown,
    }
}

/// The rating of a title in a list, from its source alone: only an adult-only source rates its
/// titles adult. A mixed source's titles are rated safe until their details say otherwise.
fn list_rating(warning: Option<ContentWarning>) -> (ContentRating, i32) {
    match warning {
        Some(ContentWarning::Nsfw) => (ContentRating::Nsfw, 1),
        _ => (ContentRating::Safe, 0),
    }
}

/// The rating a `Content rating: …` pseudo-tag states.
fn tagged_rating(genres: &[String]) -> Option<(ContentRating, i32)> {
    genres.iter().find_map(|genre| {
        let rating = genre
            .strip_prefix(CONTENT_RATING_TAG)?
            .trim()
            .to_ascii_lowercase();
        match rating.as_str() {
            "safe" => Some((ContentRating::Safe, 0)),
            "suggestive" => Some((ContentRating::Suggestive, 0)),
            "erotica" | "pornographic" => Some((ContentRating::Nsfw, 1)),
            _ => None,
        }
    })
}

/// A title as a list shows it: no details, no chapters.
pub fn card(node: &MangaNode) -> Manga {
    let (content_rating, nsfw) = list_rating(node.source.as_ref().map(|s| s.content_warning));
    Manga {
        key: media_key(MangaId::new(node.id), &node.source_id, &node.url),
        title: node.title.clone(),
        authors: None,
        artist: None,
        description: None,
        tags: None,
        cover: node
            .thumbnail_url
            .is_some()
            .then(|| cover_locator(MangaId::new(node.id), node.thumbnail_fetched_at)),
        url: None,
        status: Status::Unknown,
        content_rating,
        nsfw,
        viewer: Viewer::Default,
        chapters: None,
        catalog: None,
    }
}

/// A title with its details, from the database read of `manga(id:)`. `key` is the key the
/// host asked about, which stays the entry's identity.
pub fn detail(node: &DetailNode, key: String) -> Manga {
    let (content_rating, nsfw) = tagged_rating(&node.genre)
        .unwrap_or_else(|| list_rating(node.source.as_ref().map(|s| s.content_warning)));
    let authors: Vec<String> = split_names(node.author.as_deref());
    let mut tags: Vec<String> = Vec::new();
    for genre in &node.genre {
        let genre = genre.trim();
        if !genre.is_empty()
            && !genre.starts_with(CONTENT_RATING_TAG)
            && !tags.iter().any(|known| known == genre)
        {
            tags.push(genre.to_owned());
        }
    }
    Manga {
        key,
        title: node.title.clone(),
        authors: (!authors.is_empty()).then_some(authors),
        artist: node
            .artist
            .as_deref()
            .map(str::trim)
            .filter(|artist| !artist.is_empty())
            .map(str::to_owned),
        description: node
            .description
            .clone()
            .filter(|text| !text.trim().is_empty()),
        tags: (!tags.is_empty()).then_some(tags),
        cover: node
            .thumbnail_url
            .is_some()
            .then(|| cover_locator(MangaId::new(node.id), node.thumbnail_fetched_at)),
        url: node.real_url.clone().filter(|url| !url.is_empty()),
        status: status(node.status),
        content_rating,
        nsfw,
        viewer: Viewer::Default,
        chapters: None,
        catalog: None,
    }
}

/// Names a source joins with commas (MangaDex does for several authors).
fn split_names(text: Option<&str>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in text.unwrap_or_default().split(',') {
        let name = name.trim();
        if !name.is_empty() && !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    names
}

/// The server's `-1` for a chapter it read no number from is no number.
fn chapter_number(number: f64) -> Option<f64> {
    (number.is_finite() && (0.0..=1e9).contains(&number)).then_some(number)
}

/// Milliseconds since the epoch (`uploadDate`) as the seconds Ito takes; `0` means unknown.
fn upload_seconds(millis: i64) -> Option<f64> {
    let seconds = millis as f64 / 1000.0;
    (millis > 0 && seconds <= 1e11).then_some(seconds)
}

/// A chapter of a title. The key is the chapter's server id, which is unique in the list.
pub fn chapter(node: &ChapterNode) -> Chapter {
    let title = node.name.trim();
    Chapter {
        title: (!title.is_empty()).then(|| truncate(title, MAX_TITLE_BYTES).to_owned()),
        chapter: chapter_number(node.chapter_number),
        date_updated: upload_seconds(node.upload_date),
        scanlator: node
            .scanlator
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| Scanlator::named(truncate(name, MAX_SCANLATOR_BYTES))),
        reading_order: Some(node.source_order),
        ..Chapter::new(ChapterId::new(node.id).key(), ContentKind::Images)
    }
}

/// Chapters as Ito stores them, newest first as the server lists them, and what the list
/// covers.
pub fn catalog(complete: bool) -> ChapterCatalog {
    ChapterCatalog {
        scope: CatalogScope::Visible,
        completeness: if complete {
            CatalogCompleteness::Complete
        } else {
            CatalogCompleteness::Partial
        },
    }
}

/// A chapter of a Library-updates shelf item.
pub fn shelf_update(node: &UpdateChapter) -> ShelfUpdate {
    let mut update = ShelfUpdate::new().title(node.name.trim());
    if let Some(number) = chapter_number(node.chapter_number) {
        update = update.number(number);
    }
    if let Some(date) = upload_seconds(node.upload_date) {
        update = update.date(date);
    }
    update
}

/// What opening a title asks the server to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshPlan {
    /// Ask the source for the title's details.
    pub fetch_manga: bool,
    /// Ask the source for the title's chapters.
    pub fetch_chapters: bool,
}

/// Which parts of a title the app asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Needs {
    pub details: bool,
    pub chapters: bool,
}

impl RefreshPlan {
    /// Decides what to ask the source for, from what the server already holds.
    ///
    /// Details are fetched once, when the server has none (and the app wants them, or the
    /// chapters need them). Chapters are fetched when none were ever fetched, or when the
    /// policy's window has passed since: the server's own `chaptersAge` is used, because the
    /// plugin has no clock. Nothing is fetched for a part the app did not ask for.
    pub fn decide(title: &DetailNode, policy: RefreshPolicy, needs: Needs) -> Self {
        let never_fetched = title.chapters_fetched_at == 0;
        let stale = match policy {
            RefreshPolicy::Always => true,
            _ => policy
                .window_seconds()
                .is_some_and(|window| title.chapters_age > window),
        };
        let fetch_chapters = needs.chapters && (never_fetched || stale);
        Self {
            // A source lists the chapters of a title it has already described.
            fetch_manga: !title.initialized && (needs.details || fetch_chapters),
            fetch_chapters,
        }
    }

    pub fn any(self) -> bool {
        self.fetch_manga || self.fetch_chapters
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::{BrowseData, ChaptersData, DetailData, UpdatesData};
    use crate::testing::fixtures;
    use serde::Deserialize;

    fn data<T: for<'de> Deserialize<'de>>(fixture: &str) -> T {
        #[derive(Deserialize)]
        struct Envelope<T> {
            data: T,
        }
        serde_json::from_str::<Envelope<T>>(fixture).unwrap().data
    }

    fn detail_node(fixture: &str) -> DetailNode {
        data::<DetailData>(fixture).manga
    }

    #[test]
    fn every_manga_status_has_an_itos_status() {
        for (server, expected) in [
            (MangaStatus::Unknown, Status::Unknown),
            (MangaStatus::Ongoing, Status::Ongoing),
            (MangaStatus::Completed, Status::Completed),
            (MangaStatus::Licensed, Status::Unknown),
            (MangaStatus::PublishingFinished, Status::Completed),
            (MangaStatus::Cancelled, Status::Cancelled),
            (MangaStatus::OnHiatus, Status::Hiatus),
        ] {
            assert_eq!(
                std::mem::discriminant(&status(server)),
                std::mem::discriminant(&expected),
                "{server:?}"
            );
        }
    }

    #[test]
    fn a_card_has_a_key_a_cover_and_no_details() {
        let page: BrowseData = data(fixtures::BROWSE_LOCAL_POPULAR);
        let alpha = card(&page.page.mangas[0]);
        assert_eq!(alpha.title, "Synthetic Alpha");
        assert_eq!(
            alpha.key,
            media_key(MangaId::new(1), "0", "Synthetic Alpha")
        );
        assert_eq!(
            alpha.cover.as_deref(),
            Some(format!("ito://{PLUGIN_ID}/api/v1/manga/1/thumbnail?v=1796466118").as_str())
        );
        assert!(alpha.description.is_none() && alpha.chapters.is_none());
        assert!(matches!(alpha.content_rating, ContentRating::Safe));
    }

    #[test]
    fn a_title_not_yet_fetched_has_an_unversioned_cover() {
        let page: BrowseData = data(fixtures::BROWSE_MD_POPULAR_P1);
        let cover = card(&page.page.mangas[0]).cover.unwrap();
        assert!(cover.ends_with("/api/v1/manga/4/thumbnail"), "{cover}");
    }

    #[test]
    fn an_adult_only_source_rates_its_titles_adult_in_lists() {
        let mut node = data::<BrowseData>(fixtures::BROWSE_LOCAL_POPULAR)
            .page
            .mangas
            .remove(0);
        node.source = Some(crate::dto::SourceWarning {
            content_warning: ContentWarning::Nsfw,
        });
        let manga = card(&node);
        assert!(matches!(manga.content_rating, ContentRating::Nsfw));
        assert_eq!(manga.nsfw, 1);
        node.source = Some(crate::dto::SourceWarning {
            content_warning: ContentWarning::Mixed,
        });
        assert!(matches!(card(&node).content_rating, ContentRating::Safe));
    }

    #[test]
    fn details_map_authors_tags_description_status_and_the_web_page() {
        let node = detail_node(fixtures::DETAIL_MD);
        let manga = detail(&node, "5.deadbeef".to_owned());
        assert_eq!(manga.key, "5.deadbeef");
        assert_eq!(manga.authors, Some(vec!["Sample Author".to_owned()]));
        assert_eq!(manga.artist.as_deref(), Some("Sample Artist"));
        assert!(matches!(manga.status, Status::Ongoing));
        assert_eq!(
            manga.url.as_deref(),
            Some("https://source.example/title/00000000-0000-4000-8000-000000000005")
        );
        assert_eq!(
            manga.description, node.description,
            "the description is kept as sent"
        );
    }

    #[test]
    fn content_rating_pseudo_tags_drive_the_rating_and_leave_the_tags() {
        let mut node = detail_node(fixtures::DETAIL_MD);
        node.genre = vec![
            "Comedy".into(),
            "Content rating: Suggestive".into(),
            "Japanese".into(),
            "Comedy".into(),
            "  ".into(),
        ];
        let manga = detail(&node, "k".into());
        assert_eq!(
            manga.tags,
            Some(vec!["Comedy".to_owned(), "Japanese".to_owned()])
        );
        assert!(matches!(manga.content_rating, ContentRating::Suggestive));
        assert_eq!(manga.nsfw, 0);

        for (tag, rating, nsfw) in [
            ("Content rating: Safe", ContentRating::Safe, 0),
            ("Content rating: Erotica", ContentRating::Nsfw, 1),
            ("Content rating: Pornographic", ContentRating::Nsfw, 1),
        ] {
            node.genre = vec![tag.into()];
            let manga = detail(&node, "k".into());
            assert_eq!(
                std::mem::discriminant(&manga.content_rating),
                std::mem::discriminant(&rating)
            );
            assert_eq!(manga.nsfw, nsfw);
            assert_eq!(manga.tags, None, "only pseudo-tags");
        }
    }

    #[test]
    fn several_authors_in_one_string_are_split() {
        let mut node = detail_node(fixtures::DETAIL_MD);
        node.author = Some("Oda Eiichiro, Someone Else, Oda Eiichiro,".into());
        assert_eq!(
            detail(&node, "k".into()).authors,
            Some(vec!["Oda Eiichiro".to_owned(), "Someone Else".to_owned()])
        );
        node.author = None;
        assert_eq!(detail(&node, "k".into()).authors, None);
    }

    #[test]
    fn a_title_without_details_has_no_empty_fields() {
        let node = detail_node(fixtures::DETAIL_MD_UNINITIALIZED);
        let manga = detail(&node, "k".into());
        assert!(manga.authors.is_none() && manga.artist.is_none());
        assert!(manga.description.is_none() && manga.tags.is_none() && manga.url.is_none());
    }

    #[test]
    fn chapters_are_newest_first_with_unique_keys_and_server_numbers() {
        let nodes: ChaptersData = data(fixtures::CHAPTERS_LOCAL_BETA);
        let chapters: Vec<Chapter> = nodes.chapters.nodes.iter().map(chapter).collect();
        let numbers: Vec<Option<f64>> = chapters.iter().map(|c| c.chapter).collect();
        assert_eq!(numbers, [Some(3.0), Some(2.5), Some(2.0), Some(1.0)]);
        let mut keys: Vec<&str> = chapters.iter().map(|c| c.key.as_str()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), 4);
        assert!(
            chapters
                .iter()
                .all(|c| matches!(c.kind, ContentKind::Images))
        );
        ito_rs::catalog::validate_chapters(&chapters).expect("the SDK accepts the list");
    }

    #[test]
    fn a_chapter_without_a_number_has_none_and_dates_are_seconds() {
        let mut node = data::<ChaptersData>(fixtures::CHAPTERS_MD)
            .chapters
            .nodes
            .remove(0);
        assert_eq!(chapter(&node).date_updated, Some(1795322351.0));
        assert_eq!(
            chapter(&node).scanlator.map(|s| s.name),
            Some("Sample Scans".to_owned())
        );
        node.chapter_number = -1.0;
        node.upload_date = 0;
        node.scanlator = Some("  ".into());
        let chapter = chapter(&node);
        assert_eq!(chapter.chapter, None);
        assert_eq!(chapter.date_updated, None);
        assert!(chapter.scanlator.is_none());
        node.chapter_number = 0.0;
        assert_eq!(
            super::chapter(&node).chapter,
            Some(0.0),
            "chapter 0 is a chapter"
        );
    }

    #[test]
    fn long_titles_and_scanlators_are_cut_at_a_character() {
        let mut node = data::<ChaptersData>(fixtures::CHAPTERS_MD)
            .chapters
            .nodes
            .remove(0);
        node.name = "é".repeat(2000);
        node.scanlator = Some("ß".repeat(500));
        let chapter = chapter(&node);
        assert_eq!(chapter.title.as_deref().map(str::len), Some(1024));
        assert_eq!(chapter.scanlator.map(|s| s.name.len()), Some(256));
    }

    #[test]
    fn a_shelf_update_carries_the_number_title_and_date() {
        let updates: UpdatesData = data(fixtures::UPDATES_PAGE);
        let update = shelf_update(&updates.chapters.nodes[0]);
        assert_eq!(update.number, Some(10.0));
        assert_eq!(update.title.as_deref(), Some("Chapter 10 - Finale"));
        assert!(update.date.is_some());
    }

    fn plan(fixture: &str, policy: RefreshPolicy, details: bool, chapters: bool) -> RefreshPlan {
        RefreshPlan::decide(&detail_node(fixture), policy, Needs { details, chapters })
    }

    #[test]
    fn a_new_title_asks_the_source_for_details_and_chapters() {
        let plan = plan(
            fixtures::DETAIL_MD_UNINITIALIZED,
            RefreshPolicy::Never,
            true,
            true,
        );
        assert_eq!(
            plan,
            RefreshPlan {
                fetch_manga: true,
                fetch_chapters: true
            }
        );
    }

    #[test]
    fn nothing_is_fetched_for_a_part_the_app_did_not_ask_for() {
        let plan = plan(
            fixtures::DETAIL_MD_UNINITIALIZED,
            RefreshPolicy::Always,
            false,
            false,
        );
        assert!(!plan.any());
        let details_only = self::plan(
            fixtures::DETAIL_MD_UNINITIALIZED,
            RefreshPolicy::Always,
            true,
            false,
        );
        assert_eq!(
            details_only,
            RefreshPlan {
                fetch_manga: true,
                fetch_chapters: false
            }
        );
    }

    #[test]
    fn chapters_are_fetched_by_the_servers_age_against_the_policy() {
        let mut node = detail_node(fixtures::DETAIL_MD);
        assert!(node.initialized);
        node.chapters_fetched_at = 1_796_469_532;
        let cases = [
            (RefreshPolicy::Always, 0, true),
            (RefreshPolicy::Hour, 3600, false),
            (RefreshPolicy::Hour, 3601, true),
            (RefreshPolicy::SixHours, 6 * 3600, false),
            (RefreshPolicy::SixHours, 6 * 3600 + 1, true),
            (RefreshPolicy::Day, 24 * 3600 + 1, true),
            (RefreshPolicy::Day, 100, false),
            (RefreshPolicy::Never, 10_000_000, false),
        ];
        for (policy, age, fetch) in cases {
            node.chapters_age = age;
            let decided = RefreshPlan::decide(
                &node,
                policy,
                Needs {
                    details: true,
                    chapters: true,
                },
            );
            assert_eq!(decided.fetch_chapters, fetch, "{policy:?} at {age}s");
            assert!(!decided.fetch_manga, "the title is initialized");
        }
    }

    #[test]
    fn chapters_alone_of_a_new_title_also_fetch_its_details() {
        let plan = plan(
            fixtures::DETAIL_MD_UNINITIALIZED,
            RefreshPolicy::Hour,
            false,
            true,
        );
        assert_eq!(
            plan,
            RefreshPlan {
                fetch_manga: true,
                fetch_chapters: true
            }
        );
    }

    #[test]
    fn never_fetched_chapters_are_fetched_even_when_the_policy_is_never() {
        let mut node = detail_node(fixtures::DETAIL_MD);
        node.chapters_fetched_at = 0;
        assert!(
            RefreshPlan::decide(
                &node,
                RefreshPolicy::Never,
                Needs {
                    details: true,
                    chapters: true
                }
            )
            .fetch_chapters
        );
    }

    #[test]
    fn a_local_series_maps_its_details_file() {
        let node = detail_node(fixtures::DETAIL_LOCAL_BETA);
        let manga = detail(&node, "2.00000000".to_owned());
        assert_eq!(manga.authors, Some(vec!["Test Author".to_owned()]));
        assert_eq!(manga.artist.as_deref(), Some("Test Artist"));
        assert_eq!(
            manga.description.as_deref(),
            Some("Synthetic description for Beta.\nSecond line.")
        );
        assert_eq!(
            manga.tags,
            Some(vec!["Action".to_owned(), "Comedy".to_owned()])
        );
        assert!(manga.url.is_none(), "a local series has no web page");
    }
}
