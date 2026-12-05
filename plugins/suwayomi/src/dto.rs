//! The JSON Suwayomi sends: only the fields the plugin selects.
//!
//! 64-bit values travel as strings (`LongString`) and are read leniently, since a missing or
//! malformed one means "never" (`0`) to every consumer here. Structs that carry a credential
//! have no `Debug`.

use serde::{Deserialize, Deserializer};

/// A `LongString` or a plain number, as an `i64`; absent or unparseable is `0`.
fn long<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Long {
        Text(String),
        Number(i64),
    }
    Ok(match Option::<Long>::deserialize(deserializer)? {
        Some(Long::Text(text)) => text.parse().unwrap_or(0),
        Some(Long::Number(number)) => number,
        None => 0,
    })
}

/// A page of a Relay-style connection. `totalCount` is the size of the whole result.
#[derive(Debug, Deserialize)]
pub struct Connection<T> {
    #[serde(rename = "totalCount", default)]
    pub total_count: i64,
    pub nodes: Vec<T>,
}

/// How the server rates the content of a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub enum ContentWarning {
    #[serde(rename = "SAFE")]
    Safe,
    #[serde(rename = "MIXED")]
    Mixed,
    #[serde(rename = "NSFW")]
    Nsfw,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SourceWarning {
    #[serde(rename = "contentWarning")]
    pub content_warning: ContentWarning,
}

/// A title as lists show it.
#[derive(Debug, Clone, Deserialize)]
pub struct MangaNode {
    pub id: i32,
    #[serde(rename = "sourceId")]
    pub source_id: String,
    pub url: String,
    pub title: String,
    #[serde(rename = "thumbnailUrl")]
    pub thumbnail_url: Option<String>,
    #[serde(rename = "thumbnailUrlLastFetched", default, deserialize_with = "long")]
    pub thumbnail_fetched_at: i64,
    pub source: Option<SourceWarning>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExtensionName {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SourceNode {
    pub id: String,
    pub lang: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
    #[serde(rename = "contentWarning", default)]
    pub content_warning: ContentWarning,
    #[serde(rename = "supportsLatest", default)]
    pub supports_latest: bool,
    pub extension: Option<ExtensionName>,
}

#[derive(Debug, Deserialize)]
pub struct SourcesData {
    pub sources: Connection<SourceNode>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CategoryNode {
    pub id: i32,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct CategoriesData {
    pub categories: Connection<CategoryNode>,
}

#[derive(Debug, Deserialize)]
pub struct LibraryData {
    pub mangas: Connection<MangaNode>,
}

#[derive(Debug, Deserialize)]
pub struct HistoryChapter {
    pub manga: MangaNode,
}

#[derive(Debug, Deserialize)]
pub struct HistoryData {
    pub chapters: Connection<HistoryChapter>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateChapter {
    pub name: String,
    #[serde(rename = "chapterNumber", default = "unnumbered")]
    pub chapter_number: f64,
    #[serde(rename = "uploadDate", default, deserialize_with = "long")]
    pub upload_date: i64,
    pub manga: MangaNode,
}

#[derive(Debug, Deserialize)]
pub struct UpdatesData {
    pub chapters: Connection<UpdateChapter>,
}

/// The server's number for a chapter it could not read a number from.
fn unnumbered() -> f64 {
    -1.0
}

#[derive(Debug, Deserialize)]
pub struct BrowsePage {
    #[serde(rename = "hasNextPage")]
    pub has_next_page: bool,
    pub mangas: Vec<MangaNode>,
}

#[derive(Debug, Deserialize)]
pub struct BrowseData {
    #[serde(rename = "fetchSourceManga")]
    pub page: BrowsePage,
}

/// A publication status as the server names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub enum MangaStatus {
    #[serde(rename = "ONGOING")]
    Ongoing,
    #[serde(rename = "COMPLETED")]
    Completed,
    #[serde(rename = "LICENSED")]
    Licensed,
    #[serde(rename = "PUBLISHING_FINISHED")]
    PublishingFinished,
    #[serde(rename = "CANCELLED")]
    Cancelled,
    #[serde(rename = "ON_HIATUS")]
    OnHiatus,
    #[default]
    #[serde(other)]
    Unknown,
}

/// A title as `manga(id:)` returns it.
#[derive(Debug, Clone, Deserialize)]
pub struct DetailNode {
    pub id: i32,
    #[serde(rename = "sourceId")]
    pub source_id: String,
    pub url: String,
    #[serde(rename = "realUrl")]
    pub real_url: Option<String>,
    pub title: String,
    #[serde(rename = "thumbnailUrl")]
    pub thumbnail_url: Option<String>,
    #[serde(rename = "thumbnailUrlLastFetched", default, deserialize_with = "long")]
    pub thumbnail_fetched_at: i64,
    #[serde(default)]
    pub initialized: bool,
    pub author: Option<String>,
    pub artist: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub genre: Vec<String>,
    #[serde(default)]
    pub status: MangaStatus,
    #[serde(rename = "chaptersLastFetchedAt", default, deserialize_with = "long")]
    pub chapters_fetched_at: i64,
    /// Seconds since the chapters were last fetched; the time of the epoch when never.
    #[serde(rename = "chaptersAge", default, deserialize_with = "long")]
    pub chapters_age: i64,
    pub source: Option<SourceWarning>,
}

#[derive(Debug, Deserialize)]
pub struct DetailData {
    pub manga: DetailNode,
}

#[derive(Debug, Deserialize)]
pub struct ChapterNode {
    pub id: i32,
    pub name: String,
    #[serde(rename = "chapterNumber", default = "unnumbered")]
    pub chapter_number: f64,
    pub scanlator: Option<String>,
    #[serde(rename = "uploadDate", default, deserialize_with = "long")]
    pub upload_date: i64,
    #[serde(rename = "sourceOrder", default)]
    pub source_order: i64,
}

#[derive(Debug, Deserialize)]
pub struct ChaptersData {
    pub chapters: Connection<ChapterNode>,
}

#[derive(Debug, Deserialize)]
pub struct PagesResult {
    pub pages: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct PagesData {
    #[serde(rename = "fetchChapterPages")]
    pub result: PagesResult,
}

#[derive(Debug, Deserialize)]
pub struct OwnerManga {
    #[serde(rename = "sourceId")]
    pub source_id: String,
    pub url: String,
}

#[derive(Debug, Deserialize)]
pub struct OwnerChapter {
    #[serde(rename = "mangaId")]
    pub manga_id: i32,
    #[serde(rename = "isRead")]
    pub is_read: bool,
    pub manga: OwnerManga,
}

#[derive(Debug, Deserialize)]
pub struct ChapterOwnerData {
    pub chapter: OwnerChapter,
}

#[derive(Debug, Deserialize)]
pub struct MarkedChapter {
    #[serde(rename = "isRead")]
    pub is_read: bool,
}

#[derive(Debug, Deserialize)]
pub struct MarkedResult {
    pub chapter: MarkedChapter,
}

#[derive(Debug, Deserialize)]
pub struct MarkReadData {
    #[serde(rename = "updateChapter")]
    pub result: MarkedResult,
}

#[derive(Debug, Deserialize)]
pub struct TitleOnly {
    pub title: String,
}

#[derive(Debug, Deserialize)]
pub struct SuggestionsData {
    pub mangas: Connection<TitleOnly>,
}

#[derive(Debug, Deserialize)]
pub struct AboutServer {
    pub version: String,
}

#[derive(Debug, Deserialize)]
pub struct ProbeData {
    #[serde(rename = "aboutServer")]
    pub about: AboutServer,
}

#[derive(Debug, Deserialize)]
pub struct ServerSettings {
    #[serde(rename = "authMode")]
    pub auth_mode: String,
}

#[derive(Debug, Deserialize)]
pub struct AuthCheckData {
    pub settings: ServerSettings,
}

/// The tokens `login` returns.
#[derive(Deserialize)]
pub struct LoginTokens {
    #[serde(rename = "accessToken")]
    pub access_token: String,
    #[serde(rename = "refreshToken")]
    pub refresh_token: String,
}

#[derive(Deserialize)]
pub struct LoginData {
    pub login: LoginTokens,
}

#[derive(Deserialize)]
pub struct AccessToken {
    #[serde(rename = "accessToken")]
    pub access_token: String,
}

#[derive(Deserialize)]
pub struct RefreshTokenData {
    #[serde(rename = "refreshToken")]
    pub refreshed: AccessToken,
}

/// A tri-state filter value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub enum TriState {
    #[serde(rename = "INCLUDE")]
    Include,
    #[serde(rename = "EXCLUDE")]
    Exclude,
    #[default]
    #[serde(other)]
    Ignore,
}

impl TriState {
    /// The name the server takes in `FilterChangeInput.triState`.
    pub fn wire(self) -> &'static str {
        match self {
            TriState::Ignore => "IGNORE",
            TriState::Include => "INCLUDE",
            TriState::Exclude => "EXCLUDE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct SortState {
    pub index: i32,
    pub ascending: bool,
}

/// One filter of a source. Positions in `FilterChangeInput` are indices into these lists.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "__typename")]
pub enum FilterNode {
    CheckBoxFilter {
        name: String,
        #[serde(rename = "default", default)]
        initial: bool,
    },
    TriStateFilter {
        name: String,
        #[serde(rename = "triDefault", default)]
        initial: TriState,
    },
    TextFilter {
        name: String,
        #[serde(rename = "textDefault", default)]
        initial: Option<String>,
    },
    SelectFilter {
        name: String,
        #[serde(rename = "selectDefault", default)]
        initial: Option<i32>,
        #[serde(default)]
        values: Vec<String>,
    },
    SortFilter {
        name: String,
        #[serde(rename = "sortDefault", default)]
        initial: Option<SortState>,
        #[serde(rename = "sortValues", default)]
        values: Vec<String>,
    },
    HeaderFilter,
    SeparatorFilter,
    GroupFilter {
        name: String,
        #[serde(default)]
        filters: Vec<FilterNode>,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
pub struct SourceFilters {
    pub id: String,
    #[serde(default)]
    pub filters: Vec<FilterNode>,
}

#[derive(Debug, Deserialize)]
pub struct FiltersData {
    pub sources: Connection<SourceFilters>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::fixtures;

    fn data<T: for<'de> Deserialize<'de>>(fixture: &str) -> T {
        #[derive(Deserialize)]
        struct Envelope<T> {
            data: T,
        }
        serde_json::from_str::<Envelope<T>>(fixture)
            .expect("the fixture matches the DTO")
            .data
    }

    #[test]
    fn captured_responses_decode() {
        let _: ProbeData = data(fixtures::PROBE);
        let sources: SourcesData = data(fixtures::SOURCES);
        assert_eq!(sources.sources.nodes.len(), 3);
        let all: SourcesData = data(fixtures::SOURCES_ALL);
        assert_eq!(all.sources.nodes.len(), 63);
        let categories: CategoriesData = data(fixtures::CATEGORIES);
        assert_eq!(categories.categories.nodes.len(), 3);
        let library: LibraryData = data(fixtures::LIBRARY_PAGE);
        assert_eq!(library.mangas.total_count, 3);
        let history: HistoryData = data(fixtures::HISTORY_PAGE);
        assert_eq!(history.chapters.nodes.len(), 3);
        let updates: UpdatesData = data(fixtures::UPDATES_PAGE);
        assert_eq!(updates.chapters.total_count, 7);
        let browse: BrowseData = data(fixtures::BROWSE_MD_POPULAR_P1);
        assert!(browse.page.has_next_page);
        assert_eq!(browse.page.mangas.len(), 20);
        let detail: DetailData = data(fixtures::DETAIL_MD);
        assert_eq!(detail.manga.status, MangaStatus::Ongoing);
        let chapters: ChaptersData = data(fixtures::CHAPTERS_MD);
        assert_eq!(chapters.chapters.total_count, 8);
        let pages: PagesData = data(fixtures::PAGES_MD);
        assert_eq!(pages.result.pages.len(), 34);
        let owner: ChapterOwnerData = data(fixtures::CHAPTER_OWNER_READ);
        assert!(owner.chapter.is_read);
        let marked: MarkReadData = data(fixtures::MARK_READ_OK);
        assert!(marked.result.chapter.is_read);
        let _: serde::de::IgnoredAny = data(fixtures::REFRESH);
        let filters: FiltersData = data(fixtures::FILTERS_MD);
        assert_eq!(filters.sources.nodes[0].filters.len(), 13);
    }

    #[test]
    fn long_strings_and_numbers_both_read() {
        let from_text: DetailData = serde_json::from_str(
            r#"{"manga":{"id":1,"sourceId":"0","url":"u","realUrl":null,"title":"t","thumbnailUrl":null,
            "thumbnailUrlLastFetched":"1796466112","initialized":true,"author":null,"artist":null,
            "description":null,"genre":[],"status":"ONGOING","chaptersLastFetchedAt":1796466401,
            "chaptersAge":"3120","source":null}}"#,
        )
        .unwrap();
        assert_eq!(from_text.manga.thumbnail_fetched_at, 1796466112);
        assert_eq!(from_text.manga.chapters_fetched_at, 1796466401);
        assert_eq!(from_text.manga.chapters_age, 3120);
    }

    #[test]
    fn an_unknown_status_or_warning_reads_as_unknown() {
        let status: MangaStatus = serde_json::from_str("\"SOMETHING_NEW\"").unwrap();
        assert_eq!(status, MangaStatus::Unknown);
        let warning: ContentWarning = serde_json::from_str("\"ALARMING\"").unwrap();
        assert_eq!(warning, ContentWarning::Unknown);
    }

    #[test]
    fn an_unknown_filter_type_does_not_fail_the_list() {
        let filters: Vec<FilterNode> = serde_json::from_str(
            r#"[{"__typename":"FutureFilter","name":"x"},{"__typename":"TextFilter","name":"Author","textDefault":null}]"#,
        )
        .unwrap();
        assert!(matches!(filters[0], FilterNode::Other));
        assert!(matches!(
            filters[1],
            FilterNode::TextFilter { initial: None, .. }
        ));
    }
}
