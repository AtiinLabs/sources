//! Kavita's data, shaped the way Ito wants it.
//!
//! Pure functions only: nothing here touches the network or the host.
//!
//! # Series, volumes and chapters
//!
//! A Kavita series holds volumes, loose chapters and specials, and each *chapter* is the unit
//! with files, pages and reading progress. An Ito chapter is therefore a Kavita chapter,
//! identified by its id, which survives rescans:
//!
//! - a chapter with a number (`c010`) keeps it, and carries its volume's number when it sits in
//!   a numbered volume;
//! - a file that is a whole volume (`v02`) is a chapter with no number inside a numbered
//!   volume: it is titled `Volume 2` and carries `volume = 2`;
//! - a special has neither number, and is titled by its name;
//! - a chapter file that covers several numbers (`c001-003`) takes the first number and is
//!   titled by the range.
//!
//! Kavita marks "no number" with the sentinel `-100000`, which is never shown or synced as a
//! number. Kavita lists a chapter under both its volume and the series' chapters, so a chapter
//! is emitted once, with its volume when it has a numbered one.

use std::collections::HashSet;

use ito_rs::models::manga::{Chapter, ContentRating, Manga, Status, Viewer};
use ito_rs::models::{ContentKind, Page, PageContent};
use ito_rs::sync::RemoteStatus;

use crate::dto::{ChapterDto, NamedDto, SeriesDetailDto, SeriesDto, SeriesMetadataDto, VolumeDto};
use crate::image::Image;
use crate::time;

/// What Kavita stores as the number of a chapter or volume that has none.
pub const NO_NUMBER: f64 = -100_000.0;

/// `MangaFormat` as Kavita numbers it.
const FORMAT_UNKNOWN: i64 = 2;
const FORMAT_EPUB: i64 = 3;

/// A series cover as an `ito://` URL.
///
/// Ito resolves `ito://<plugin id>/<path>` through the native image-request descriptor, or
/// `handle_image` on older hosts. The locator contains neither a server nor credentials, so a
/// cover saved in the library keeps working after the server URL changes.
pub fn cover_url(series_id: i64) -> String {
    Image::SeriesCover(series_id).locator()
}

/// A chapter page as a plugin-owned locator. Pages count from 0, as Ito's do.
pub fn page_url(chapter_id: i64, index: i64) -> String {
    Image::Page {
        chapter: chapter_id,
        page: index,
    }
    .locator()
}

/// Where the series opens in Kavita's web app.
fn series_web_url(base: &str, library_id: i64, series_id: i64) -> String {
    format!("{base}/library/{library_id}/series/{series_id}")
}

/// The title Ito shows for a series: its name, else its id.
pub fn series_title(series: &SeriesDto) -> String {
    non_blank(&series.name).map_or_else(|| series.id.to_string(), str::to_owned)
}

/// A series as Ito's title, with details when its metadata is at hand and without chapters.
pub fn series_to_manga(
    series: &SeriesDto,
    metadata: Option<&SeriesMetadataDto>,
    base: &str,
) -> Manga {
    let (authors, description, tags, status, content_rating) = match metadata {
        Some(metadata) => (
            authors(metadata),
            non_blank(&metadata.summary).map(str::to_owned),
            some_if_any(unique(
                metadata
                    .genres
                    .iter()
                    .chain(&metadata.tags)
                    .map(NamedDto::label),
            )),
            status_for(metadata.publication_status),
            content_rating_for(metadata.age_rating),
        ),
        None => (None, None, None, Status::Unknown, ContentRating::Safe),
    };
    let nsfw = i32::from(matches!(content_rating, ContentRating::Nsfw));
    Manga {
        key: series.id.to_string(),
        title: series_title(series),
        authors,
        artist: None,
        description,
        tags,
        cover: Some(cover_url(series.id)),
        url: Some(series_web_url(base, series.library_id, series.id)),
        status,
        content_rating,
        nsfw,
        // Kavita keeps the reading direction per user in its reader, not as series metadata.
        viewer: Viewer::Default,
        chapters: None,
        catalog: None,
    }
}

/// A series card from nothing but its id and name, which is all some feeds carry.
pub fn series_stub(id: i64, name: &str) -> Manga {
    Manga {
        key: id.to_string(),
        title: non_blank(name).map_or_else(|| id.to_string(), str::to_owned),
        authors: None,
        artist: None,
        description: None,
        tags: None,
        cover: Some(cover_url(id)),
        url: None,
        status: Status::Unknown,
        content_rating: ContentRating::Safe,
        nsfw: 0,
        viewer: Viewer::Default,
        chapters: None,
        catalog: None,
    }
}

/// Drops later entries that repeat an earlier entry's key. Ito lists identify titles by key, and
/// a feed can name one series more than once.
pub fn dedupe(entries: Vec<Manga>) -> Vec<Manga> {
    let mut seen = HashSet::new();
    entries
        .into_iter()
        .filter(|manga| seen.insert(manga.key.clone()))
        .collect()
}

/// Writers and pencillers, each once, in the order Kavita lists them.
fn authors(metadata: &SeriesMetadataDto) -> Option<Vec<String>> {
    some_if_any(unique(
        metadata
            .writers
            .iter()
            .chain(&metadata.pencillers)
            .map(NamedDto::label),
    ))
}

/// `PublicationStatus`: 0 ongoing, 1 hiatus, 2 completed, 3 cancelled, 4 ended.
pub fn status_for(status: i64) -> Status {
    match status {
        0 => Status::Ongoing,
        1 => Status::Hiatus,
        2 | 4 => Status::Completed,
        3 => Status::Cancelled,
        _ => Status::Unknown,
    }
}

/// A series' publication status as the sync wire reports it.
pub fn remote_status_for(status: i64) -> RemoteStatus {
    match status {
        0 => RemoteStatus::Ongoing,
        1 => RemoteStatus::Hiatus,
        2 | 4 => RemoteStatus::Completed,
        3 => RemoteStatus::Cancelled,
        _ => RemoteStatus::Unknown,
    }
}

/// `AgeRating`: 9 to 11 are mature teen and adult, 12 to 14 are adults only.
fn content_rating_for(age_rating: i64) -> ContentRating {
    match age_rating {
        12..=14 => ContentRating::Nsfw,
        9..=11 => ContentRating::Suggestive,
        _ => ContentRating::Safe,
    }
}

/// How an Ito chapter is read, or `None` for a chapter Ito cannot read: one with no pages, or
/// a file Kavita could not identify.
pub fn chapter_kind(chapter: &ChapterDto) -> Option<ContentKind> {
    if chapter.pages <= 0 {
        return None;
    }
    match chapter.files.first().map(|file| file.format) {
        Some(FORMAT_UNKNOWN) => None,
        // Reflowable text; Kavita renders each spine document as an HTML page.
        Some(FORMAT_EPUB) => Some(ContentKind::Text),
        // Image archives, image folders and PDFs (which Kavita renders to images).
        _ => Some(ContentKind::Images),
    }
}

/// Whether the chapter is read to its end: a chapter of `n` pages is complete at `n`.
pub fn is_complete(chapter: &ChapterDto) -> bool {
    chapter.pages > 0 && chapter.pages_read >= chapter.pages
}

/// Every chapter of a series exactly once, with the numbered volume it sits in, in Kavita's
/// order: volumes, then the series' own chapters, then specials.
pub fn flatten(detail: &SeriesDetailDto) -> Vec<(&ChapterDto, Option<&VolumeDto>)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let in_volumes = detail.volumes.iter().flat_map(|volume| {
        volume
            .chapters
            .iter()
            .map(move |chapter| (chapter, Some(volume)))
    });
    let loose = detail.chapters.iter().map(|chapter| (chapter, None));
    let specials = detail.specials.iter().map(|chapter| (chapter, None));
    for (chapter, volume) in in_volumes.chain(loose).chain(specials) {
        if seen.insert(chapter.id) {
            out.push((chapter, volume));
        }
    }
    out
}

/// A volume's number, unless it is the one that holds numberless chapters.
fn volume_number(volume: Option<&VolumeDto>) -> Option<f64> {
    volume
        .map(|volume| volume.min_number)
        .filter(|number| real_number(*number))
}

/// A chapter's number if it has one the SDK accepts.
pub fn chapter_number(chapter: &ChapterDto) -> Option<f64> {
    if chapter.is_special {
        return None;
    }
    Some(chapter.min_number).filter(|number| real_number(*number))
}

fn real_number(number: f64) -> bool {
    number.is_finite()
        && number >= 0.0
        && (number - NO_NUMBER).abs() > 1.0
        && number <= ito_rs::catalog::MAX_ABS_NUMBER
}

/// The readable chapters of a series, newest first like Ito's other sources.
///
/// Ordering follows the number (the volume's, for a volume that is one chapter); equal numbers
/// keep Kavita's order, reversed along with the rest, and unnumbered chapters come last.
pub fn chapters(detail: &SeriesDetailDto) -> Vec<Chapter> {
    let mut chapters: Vec<(f64, Chapter)> = flatten(detail)
        .into_iter()
        .rev()
        .filter_map(|(chapter, volume)| {
            let built = chapter_of(chapter, volume)?;
            let key = built.chapter.or(built.volume).unwrap_or(f64::NEG_INFINITY);
            Some((key, built))
        })
        .collect();
    chapters.sort_by(|a, b| b.0.total_cmp(&a.0));
    chapters.into_iter().map(|(_, chapter)| chapter).collect()
}

fn chapter_of(chapter: &ChapterDto, volume: Option<&VolumeDto>) -> Option<Chapter> {
    let kind = chapter_kind(chapter)?;
    let number = chapter_number(chapter);
    let volume_number = volume_number(volume);
    Some(Chapter {
        title: chapter_title(chapter, number, volume_number),
        volume: volume_number,
        chapter: number,
        date_updated: chapter_date(chapter),
        ..Chapter::new(chapter.id.to_string(), kind)
    })
}

/// The title Ito shows for a chapter, or `None` to let it show "Chapter N".
fn chapter_title(chapter: &ChapterDto, number: Option<f64>, volume: Option<f64>) -> Option<String> {
    let named = non_blank(&chapter.title_name)
        .map(collapse)
        .filter(|title| title.len() <= ito_rs::catalog::MAX_TITLE_BYTES);
    if named.is_some() {
        return named;
    }
    let title = match number {
        Some(first) => {
            // A file that covers a run of chapters says which.
            let last = chapter.max_number;
            (real_number(last) && last > first)
                .then(|| format!("Chapters {}-{}", plain(first), plain(last)))
        }
        None if chapter.is_special => non_blank(&chapter.title)
            .or_else(|| non_blank(&chapter.range))
            .map(collapse),
        None => volume.map(|volume| format!("Volume {}", plain(volume))),
    };
    title.filter(|title| title.len() <= ito_rs::catalog::MAX_TITLE_BYTES)
}

/// A number the way a person writes it: `10`, not `10.0`; `2.5`.
pub fn plain(number: f64) -> String {
    if number.fract() == 0.0 {
        format!("{number:.0}")
    } else {
        format!("{number}")
    }
}

/// The release date if Kavita knows it and it fits the SDK, otherwise a valid added date.
fn chapter_date(chapter: &ChapterDto) -> Option<f64> {
    let within_limit = |date: &f64| date.is_finite() && date.abs() <= ito_rs::catalog::MAX_ABS_DATE;
    time::epoch_seconds_if_set(&chapter.release_date)
        .filter(within_limit)
        .or_else(|| time::epoch_seconds_if_set(&chapter.created_utc).filter(within_limit))
}

/// A page as a reader page. `index` counts from 0, as Ito's pages do.
pub fn page(index: i32, content: PageContent) -> Page {
    Page {
        index,
        content,
        has_description: false,
        description: None,
        headers: None,
    }
}

fn non_blank(text: &str) -> Option<&str> {
    let text = text.trim();
    if text.is_empty() { None } else { Some(text) }
}

/// Runs of whitespace as single spaces: Kavita leaves gaps where it removed a token from a
/// file name (`Series  Extra Story`).
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The non-blank items, each once (ignoring case), in their original order.
fn unique<'a>(items: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter_map(non_blank)
        .filter(|item| seen.insert(item.to_lowercase()))
        .map(str::to_owned)
        .collect()
}

fn some_if_any(items: Vec<String>) -> Option<Vec<String>> {
    if items.is_empty() { None } else { Some(items) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn detail(value: serde_json::Value) -> SeriesDetailDto {
        serde_json::from_value(value).unwrap()
    }

    fn file(format: i64) -> serde_json::Value {
        json!({ "format": format, "pages": 3 })
    }

    fn chapter_json(id: i64, number: f64, extra: serde_json::Value) -> serde_json::Value {
        let mut chapter = json!({
            "id": id,
            "minNumber": number,
            "maxNumber": number,
            "pages": 3,
            "files": [file(1)],
        });
        for (key, value) in extra.as_object().unwrap() {
            chapter[key] = value.clone();
        }
        chapter
    }

    #[test]
    fn covers_and_pages_are_plugin_locators_without_a_server_or_key() {
        assert_eq!(
            cover_url(5),
            "ito://com.atiinlabs.kavita/api/Image/series-cover?seriesId=5"
        );
        assert_eq!(
            page_url(9, 0),
            "ito://com.atiinlabs.kavita/api/Reader/image?chapterId=9&page=0&extractPdf=true"
        );
    }

    #[test]
    fn a_series_maps_with_every_detail() {
        let series: SeriesDto = serde_json::from_value(
            json!({ "id": 1, "name": "Alpha Series", "libraryId": 2, "pages": 15 }),
        )
        .unwrap();
        let metadata: SeriesMetadataDto = serde_json::from_value(json!({
            "summary": " A detective returns. ",
            "genres": [{ "title": "Drama" }, { "title": "Mystery" }],
            "tags": [{ "title": "drama" }, { "title": "Noir" }],
            "writers": [{ "name": "Aiko Tanaka" }],
            "pencillers": [{ "name": "Aiko Tanaka" }, { "name": "Ren Ito" }],
            "publicationStatus": 0,
            "ageRating": 8,
        }))
        .unwrap();
        let manga = series_to_manga(&series, Some(&metadata), "https://kavita.test");

        assert_eq!(manga.key, "1");
        assert_eq!(manga.title, "Alpha Series");
        assert_eq!(manga.description.as_deref(), Some("A detective returns."));
        assert_eq!(
            manga.authors,
            Some(vec!["Aiko Tanaka".to_owned(), "Ren Ito".to_owned()])
        );
        // Genres, then tags, each once ignoring case.
        assert_eq!(
            manga.tags,
            Some(vec![
                "Drama".to_owned(),
                "Mystery".to_owned(),
                "Noir".to_owned()
            ])
        );
        assert_eq!(
            manga.url.as_deref(),
            Some("https://kavita.test/library/2/series/1")
        );
        assert!(matches!(manga.status, Status::Ongoing));
        assert!(matches!(manga.viewer, Viewer::Default));
        assert!(matches!(manga.content_rating, ContentRating::Safe));
        assert!(manga.chapters.is_none());
    }

    #[test]
    fn a_series_without_metadata_still_maps_its_identity() {
        let series: SeriesDto =
            serde_json::from_value(json!({ "id": 3, "name": "  ", "libraryId": 1 })).unwrap();
        let manga = series_to_manga(&series, None, "https://kavita.test");
        assert_eq!(manga.title, "3");
        assert!(manga.description.is_none() && manga.authors.is_none() && manga.tags.is_none());
        assert!(matches!(manga.status, Status::Unknown));
    }

    #[test]
    fn publication_statuses_and_ratings_have_ito_equivalents() {
        for (kavita, ito) in [
            (0, "Ongoing"),
            (1, "Hiatus"),
            (2, "Completed"),
            (3, "Cancelled"),
            (4, "Completed"),
            (9, "Unknown"),
        ] {
            assert_eq!(format!("{:?}", status_for(kavita)), ito, "{kavita}");
        }
        for (rating, expected) in [
            (0, "Safe"),
            (8, "Safe"),
            (9, "Suggestive"),
            (11, "Suggestive"),
            (12, "Nsfw"),
            (14, "Nsfw"),
            (-1, "Safe"),
        ] {
            assert_eq!(
                format!("{:?}", content_rating_for(rating)),
                expected,
                "{rating}"
            );
        }
        let adult = series_to_manga(
            &SeriesDto::default(),
            Some(&SeriesMetadataDto {
                age_rating: 13,
                ..SeriesMetadataDto::default()
            }),
            "https://kavita.test",
        );
        assert_eq!(adult.nsfw, 1);
    }

    #[test]
    fn a_numbered_volume_of_numbered_chapters_carries_its_volume() {
        let detail = detail(json!({
            "volumes": [{
                "id": 12, "minNumber": 2, "name": "Volume 2",
                "chapters": [chapter_json(12, 10.0, json!({})), chapter_json(13, 11.0, json!({}))]
            }],
            // Kavita repeats the volume's chapters among the series' own.
            "chapters": [
                chapter_json(15, 1.0, json!({})),
                chapter_json(12, 10.0, json!({})),
                chapter_json(13, 11.0, json!({})),
            ],
        }));
        let chapters = chapters(&detail);
        let seen: Vec<_> = chapters
            .iter()
            .map(|c| (c.key.as_str(), c.chapter, c.volume))
            .collect();
        assert_eq!(
            seen,
            [
                ("13", Some(11.0), Some(2.0)),
                ("12", Some(10.0), Some(2.0)),
                ("15", Some(1.0), None),
            ]
        );
    }

    #[test]
    fn a_volume_file_is_a_numberless_chapter_titled_by_its_volume() {
        let detail = detail(json!({
            "volumes": [{
                "id": 1, "minNumber": 1,
                "chapters": [chapter_json(1, NO_NUMBER, json!({ "range": "-100000" }))]
            }]
        }));
        let [chapter] = chapters(&detail).try_into().expect("one chapter");
        assert_eq!(chapter.key, "1");
        assert_eq!(chapter.chapter, None);
        assert_eq!(chapter.volume, Some(1.0));
        assert_eq!(chapter.title.as_deref(), Some("Volume 1"));
        assert!(matches!(chapter.kind, ContentKind::Images));
    }

    #[test]
    fn a_volume_with_its_own_title_keeps_it() {
        let detail = detail(json!({
            "volumes": [{
                "id": 14, "minNumber": 1,
                "chapters": [chapter_json(17, NO_NUMBER, json!({
                    "titleName": "Harbor Notes: The Dawn",
                    "files": [file(3)],
                }))]
            }]
        }));
        let [chapter] = chapters(&detail).try_into().expect("one chapter");
        assert_eq!(chapter.title.as_deref(), Some("Harbor Notes: The Dawn"));
        assert!(matches!(chapter.kind, ContentKind::Text));
    }

    #[test]
    fn specials_have_no_number_and_a_tidied_title_and_sort_last() {
        let detail = detail(json!({
            "chapters": [chapter_json(15, 1.0, json!({}))],
            "specials": [chapter_json(11, NO_NUMBER, json!({
                "isSpecial": true,
                "title": "Delta Series  Extra Story",
                "range": "Delta Series SP01 Extra Story",
            }))],
        }));
        let chapters = chapters(&detail);
        let titles: Vec<_> = chapters
            .iter()
            .map(|c| (c.key.as_str(), c.title.as_deref(), c.chapter))
            .collect();
        assert_eq!(
            titles,
            [
                ("15", None, Some(1.0)),
                ("11", Some("Delta Series Extra Story"), None)
            ]
        );
    }

    #[test]
    fn a_chapter_that_spans_numbers_says_so() {
        let detail = detail(json!({
            "chapters": [chapter_json(3, 1.0, json!({ "maxNumber": 3.0 }))]
        }));
        let [chapter] = chapters(&detail).try_into().expect("one chapter");
        assert_eq!(chapter.chapter, Some(1.0));
        assert_eq!(chapter.title.as_deref(), Some("Chapters 1-3"));
    }

    #[test]
    fn fractional_and_zero_numbers_are_real_numbers() {
        let detail = detail(json!({
            "chapters": [chapter_json(1, 2.5, json!({})), chapter_json(2, 0.0, json!({}))]
        }));
        let numbers: Vec<_> = chapters(&detail).iter().map(|c| c.chapter).collect();
        assert_eq!(numbers, [Some(2.5), Some(0.0)]);
    }

    #[test]
    fn chapters_ito_cannot_read_are_left_out() {
        let detail = detail(json!({
            "chapters": [
                chapter_json(1, 1.0, json!({ "pages": 0 })),
                chapter_json(2, 2.0, json!({ "files": [file(2)] })),
                chapter_json(3, 3.0, json!({})),
            ]
        }));
        let keys: Vec<_> = chapters(&detail).iter().map(|c| c.key.clone()).collect();
        assert_eq!(keys, ["3"]);
    }

    #[test]
    fn the_unset_date_sentinel_is_not_a_date() {
        let detail = detail(json!({
            "chapters": [
                chapter_json(1, 1.0, json!({
                    "releaseDate": "0001-01-01T00:00:00",
                    "createdUtc": "2026-12-08T17:38:55.799955"
                })),
                chapter_json(2, 2.0, json!({
                    "releaseDate": "2021-03-04T00:00:00",
                    "createdUtc": "2026-12-08T17:38:55.799955"
                })),
                chapter_json(3, 3.0, json!({
                    "releaseDate": "0001-01-01T00:00:00",
                    "createdUtc": "0001-01-01T00:00:00"
                })),
            ]
        }));
        let dates: Vec<_> = chapters(&detail)
            .iter()
            .rev()
            .map(|c| c.date_updated)
            .collect();
        assert_eq!(
            dates,
            [Some(1_796_751_535.799_955), Some(1_614_816_000.0), None]
        );
    }

    #[test]
    fn numbers_read_the_way_a_person_writes_them() {
        assert_eq!(plain(10.0), "10");
        assert_eq!(plain(2.5), "2.5");
    }
}
