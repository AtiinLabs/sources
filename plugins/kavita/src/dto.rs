//! The JSON Kavita sends, reduced to the fields the plugin reads.
//!
//! Kavita answers `null` for many fields it leaves unset, and several of its list endpoints
//! carry their paging in a response header rather than the body, so every field here tolerates
//! `null` and absence. Nothing in this module can hold a credential except [`LoginDto`], which
//! redacts itself.

use std::fmt;

use serde::{Deserialize, Deserializer};

/// A field that may be missing or `null`: either way it is the type's default.
fn nullable<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// The paging Kavita reports in the `Pagination` response header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pagination {
    pub current_page: i64,
    pub items_per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

impl Pagination {
    /// Whether Kavita has pages after the one it just sent.
    pub fn has_next(&self) -> bool {
        self.current_page < self.total_pages
    }
}

/// One page of a list, with the paging its response header carried when there was one.
#[derive(Debug, Clone)]
pub struct Paged<T> {
    pub items: Vec<T>,
    pub pagination: Option<Pagination>,
    /// How many items the request asked for.
    pub requested: i32,
}

impl<T> Paged<T> {
    /// Whether another page follows. A server that sent no paging header is taken at its word
    /// only when this page came back full.
    pub fn has_next(&self) -> bool {
        match self.pagination {
            Some(pagination) => pagination.has_next(),
            None => usize::try_from(self.requested)
                .is_ok_and(|size| size > 0 && self.items.len() >= size),
        }
    }
}

/// `GET /api/Account` and the `POST /api/Account/login` reply, minus every secret.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountDto {
    #[serde(default, deserialize_with = "nullable")]
    pub id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub username: String,
    #[serde(default, deserialize_with = "nullable")]
    pub roles: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub kavita_version: String,
    #[serde(default)]
    pub age_restriction: Option<AgeRestrictionDto>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgeRestrictionDto {
    #[serde(default, deserialize_with = "nullable")]
    pub age_rating: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub include_unknowns: bool,
}

/// What `POST /api/Account/login` and `POST /api/Plugin/authenticate` answer: the account's
/// default auth key and a JWT. Debug output never shows either.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginDto {
    #[serde(default, deserialize_with = "nullable")]
    pub username: String,
    #[serde(default, deserialize_with = "nullable")]
    pub api_key: String,
    #[serde(default, deserialize_with = "nullable")]
    pub token: String,
}

impl fmt::Debug for LoginDto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LoginDto(<redacted>)")
    }
}

/// An auth key by its label and dates. The key's value is deliberately not a field.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthKeyDto {
    #[serde(default, deserialize_with = "nullable")]
    pub id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub created_at_utc: String,
    #[serde(default, deserialize_with = "nullable")]
    pub expires_at_utc: String,
}

/// `GET /api/Plugin/authkey-expires`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthKeyExpiryDto {
    #[serde(default, deserialize_with = "nullable")]
    pub expires_at: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryDto {
    #[serde(default, deserialize_with = "nullable")]
    pub id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub name: String,
    #[serde(default, rename = "type", deserialize_with = "nullable")]
    pub kind: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub folders: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub last_scanned: String,
}

/// A series as the list and detail endpoints send it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesDto {
    #[serde(default, deserialize_with = "nullable")]
    pub id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub localized_name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub pages: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub pages_read: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub library_id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub library_name: String,
    /// `MangaFormat`: 0 image, 1 archive, 2 unknown, 3 EPUB, 4 PDF.
    #[serde(default, deserialize_with = "nullable")]
    pub format: i64,
}

/// A name or title Kavita lists for a genre, a tag or a person.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct NamedDto {
    #[serde(default, deserialize_with = "nullable")]
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub title: String,
}

impl NamedDto {
    /// The label: people carry `name`, genres and tags carry `title`.
    pub fn label(&self) -> &str {
        if self.name.trim().is_empty() {
            &self.title
        } else {
            &self.name
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesMetadataDto {
    #[serde(default, deserialize_with = "nullable")]
    pub summary: String,
    #[serde(default, deserialize_with = "nullable")]
    pub genres: Vec<NamedDto>,
    #[serde(default, deserialize_with = "nullable")]
    pub tags: Vec<NamedDto>,
    #[serde(default, deserialize_with = "nullable")]
    pub writers: Vec<NamedDto>,
    #[serde(default, deserialize_with = "nullable")]
    pub pencillers: Vec<NamedDto>,
    #[serde(default, deserialize_with = "nullable")]
    pub age_rating: i64,
    /// `PublicationStatus`: 0 ongoing, 1 hiatus, 2 completed, 3 cancelled, 4 ended.
    #[serde(default, deserialize_with = "nullable")]
    pub publication_status: i64,
}

/// `GET /api/Series/series-detail`: every volume and chapter of a series.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesDetailDto {
    #[serde(default, deserialize_with = "nullable")]
    pub specials: Vec<ChapterDto>,
    #[serde(default, deserialize_with = "nullable")]
    pub chapters: Vec<ChapterDto>,
    #[serde(default, deserialize_with = "nullable")]
    pub volumes: Vec<VolumeDto>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeDto {
    #[serde(default, deserialize_with = "nullable")]
    pub id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub min_number: f64,
    #[serde(default, deserialize_with = "nullable")]
    pub chapters: Vec<ChapterDto>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChapterDto {
    #[serde(default, deserialize_with = "nullable")]
    pub id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub volume_id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub min_number: f64,
    #[serde(default, deserialize_with = "nullable")]
    pub max_number: f64,
    #[serde(default, deserialize_with = "nullable")]
    pub range: String,
    #[serde(default, deserialize_with = "nullable")]
    pub title: String,
    #[serde(default, deserialize_with = "nullable")]
    pub title_name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub is_special: bool,
    #[serde(default, deserialize_with = "nullable")]
    pub pages: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub pages_read: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub files: Vec<FileDto>,
    #[serde(default, deserialize_with = "nullable")]
    pub release_date: String,
    #[serde(default, deserialize_with = "nullable")]
    pub created_utc: String,
    #[serde(default, deserialize_with = "nullable")]
    pub last_reading_progress_utc: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDto {
    #[serde(default, deserialize_with = "nullable")]
    pub pages: i64,
    /// `MangaFormat`, as for a series.
    #[serde(default, deserialize_with = "nullable")]
    pub format: i64,
}

/// `GET /api/Reader/chapter-info`: how many pages a chapter has. Kavita extracts the chapter to
/// answer, so only the page listing asks.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChapterInfoDto {
    #[serde(default, deserialize_with = "nullable")]
    pub series_id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub volume_id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub library_id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub pages: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionDto {
    #[serde(default, deserialize_with = "nullable")]
    pub id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub title: String,
    #[serde(default, deserialize_with = "nullable")]
    pub item_count: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub owner: String,
    #[serde(default, deserialize_with = "nullable")]
    pub promoted: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadingListDto {
    #[serde(default, deserialize_with = "nullable")]
    pub id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub title: String,
    #[serde(default, deserialize_with = "nullable")]
    pub item_count: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub owner_user_name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub promoted: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadingListItemDto {
    #[serde(default, deserialize_with = "nullable")]
    pub id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub series_id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub series_name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub pages_read: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub pages_total: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub title: String,
}

/// One row of `POST /api/Series/recently-updated-series`: a series with new chapters.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentlyUpdatedDto {
    #[serde(default, deserialize_with = "nullable")]
    pub series_id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub series_name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfoDto {
    #[serde(default, deserialize_with = "nullable")]
    pub kavita_version: String,
    #[serde(default, deserialize_with = "nullable")]
    pub is_docker: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerStatsDto {
    #[serde(default, deserialize_with = "nullable")]
    pub series_count: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub volume_count: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub chapter_count: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub total_files: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub total_size: i64,
}

/// One of Kavita's recurring background jobs.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDto {
    #[serde(default, deserialize_with = "nullable")]
    pub title: String,
    #[serde(default, deserialize_with = "nullable")]
    pub last_execution_utc: String,
    #[serde(default, deserialize_with = "nullable")]
    pub cron: String,
}
