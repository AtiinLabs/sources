//! Reading progress between Ito and Komga.
//!
//! Komga has no library membership, categories or bookmarks that map onto Ito's, so only read
//! state and page progress sync, in both directions. A series is the entry and a book is the
//! chapter; both keep Komga's own ids.
//!
//! Pushes are desired-state writes that are safe to replay. Each one reads the book afresh,
//! checks it belongs to the entry Ito named, and writes only when the server differs. A write
//! counts only when Komga acknowledges it with its documented empty 204. Automatic progress
//! never lowers a page and never writes to a book that is already read; unread happens only
//! when the user marked a chapter unread in Ito.
//!
//! Pulls report what Komga holds for every book of a series, one request per series, never the
//! aggregate counts and never an entity timestamp (a book's own `lastModified` does not move
//! when progress does). Pages are 1-based in Komga and 0-based in Ito.

use ito_rs::Error;
use ito_rs::error::ErrorCategory;
use ito_rs::sync::{
    CategoryModel, EntryRef, ErrorCategoryWire, EventOutcome, MediaKindWire, PullScope, ReadOrigin,
    RemoteChapterState, RemoteEntryState, SyncEvent, SyncEventResult, SyncInfo, SyncPullRequest,
    SyncPullResponse, SyncPushRequest, SyncPushResponse, SyncTopic,
};

use crate::api::{Client, SeriesQuery};
use crate::dto::BookDto;
use crate::error::{self, Failure, Result};
use crate::host::Host;
use crate::mapping;
use crate::time;
use ito_rs::models::ContentKind;

/// Events per push. Each one costs a read and at most one write.
const MAX_EVENTS: u32 = 20;

/// Series fetched for one page of a library pull. Every series with progress costs a request
/// for its books, so a page stays well inside the host's time limit.
const SERIES_PER_PULL_PAGE: u32 = 20;

/// Books one entry may carry; the wire format refuses more.
const MAX_CHAPTERS: usize = 20_000;

/// What the plugin syncs and in which directions.
pub fn info() -> SyncInfo {
    let topics = vec![SyncTopic::ReadState, SyncTopic::PageProgress];
    SyncInfo {
        v: 1,
        push_topics: topics.clone(),
        pull_topics: topics,
        pull_scopes: vec![PullScope::Entry, PullScope::Library],
        kinds: vec![MediaKindWire::Manga],
        categories: CategoryModel::None,
        max_events_per_push: Some(MAX_EVENTS),
    }
}

/// Applies the events in order and reports each one.
///
/// After the first failure the rest are reported as not attempted: a write whose outcome is
/// unknown must not be followed by one that depends on its order, and a later replay settles
/// them all.
pub fn push(host: &impl Host, request: &SyncPushRequest) -> Result<SyncPushResponse> {
    if request.v != 1
        || request.entry.kind != MediaKindWire::Manga
        || request.events.len() > MAX_EVENTS as usize
    {
        return Err(invalid_request());
    }
    let client = Client::connect(host)?;
    let mut results = Vec::with_capacity(request.events.len());
    let mut blocked = false;
    for envelope in &request.events {
        let result = if blocked {
            failed(
                envelope.id,
                ErrorCategoryWire::Other,
                "previous.not_applied",
            )
        } else {
            match apply(&client, &request.entry, &envelope.event) {
                Ok(outcome) => SyncEventResult {
                    id: envelope.id,
                    outcome,
                    category: None,
                    code: None,
                },
                Err(failure) => {
                    blocked = true;
                    let (category, code) = classify(failure);
                    failed(envelope.id, category, code)
                }
            }
        };
        results.push(result);
    }
    Ok(SyncPushResponse { v: 1, results })
}

fn failed(id: u64, category: ErrorCategoryWire, code: &str) -> SyncEventResult {
    SyncEventResult {
        id,
        outcome: EventOutcome::Error,
        category: Some(category),
        code: Some(code.to_owned()),
    }
}

/// The wire category and fixed code for a failure. Neither ever carries server content.
fn classify(failure: Failure) -> (ErrorCategoryWire, &'static str) {
    let code = match &failure {
        Failure::Refused { code, .. } => code,
        Failure::NotConfigured | Failure::MissingCredentials => "settings.incomplete",
        Failure::Rejected(_) => "remote.rejected",
        Failure::Unreachable => "remote.unreachable",
        Failure::Other(error) => match error.category() {
            ErrorCategory::NotFound => "remote.not_found",
            ErrorCategory::Server => "remote.server_error",
            _ => "remote.not_acknowledged",
        },
    };
    let category = match Error::from(failure).category() {
        ErrorCategory::NeedsSetup => ErrorCategoryWire::NeedsSetup,
        ErrorCategory::Unauthorized | ErrorCategory::NeedsLogin => ErrorCategoryWire::Unauthorized,
        ErrorCategory::Network => ErrorCategoryWire::Network,
        ErrorCategory::Server => ErrorCategoryWire::Server,
        ErrorCategory::NotFound => ErrorCategoryWire::NotFound,
        _ => ErrorCategoryWire::Other,
    };
    (category, code)
}

fn invalid_request() -> Failure {
    error::refused(
        "request.invalid",
        "Ito sent Komga a sync request this plugin can't handle.",
    )
}

fn apply(
    client: &Client<'_, impl Host>,
    entry: &EntryRef,
    event: &SyncEvent,
) -> Result<EventOutcome> {
    match event {
        SyncEvent::ChapterRead {
            chapter,
            read,
            origin,
            ..
        } => {
            let book = owned_book(client, entry, &chapter.key)?;
            if *read {
                if is_completed(&book) {
                    return Ok(EventOutcome::AlreadyApplied);
                }
                return acknowledged(client.complete(&book.id));
            }
            // Only the user's own unread, never a side effect of marking other chapters.
            if *origin != ReadOrigin::Manual {
                return Ok(EventOutcome::Unsupported);
            }
            if book.read_progress.is_none() {
                return Ok(EventOutcome::AlreadyApplied);
            }
            acknowledged(client.clear_progress(&book.id))
        }
        SyncEvent::PageProgress {
            chapter,
            page,
            page_count,
            ..
        } => {
            let book = owned_book(client, entry, &chapter.key)?;
            // An EPUB read as text has its own pages, which are not Komga's.
            if mapping::chapter_kind(&book.media) == ContentKind::Text {
                return Ok(EventOutcome::Unsupported);
            }
            if is_completed(&book) {
                return Ok(EventOutcome::AlreadyApplied);
            }
            let pages = book.media.pages_count;
            // Ito's page numbers follow its own page list, so a different count means this is
            // not the file Ito read.
            if pages <= 0 || page_count.is_some_and(|count| i64::from(count) != pages) {
                return Err(error::refused(
                    "page_count.mismatch",
                    "Komga's page count for this book differs from Ito's. Refresh the title and try again.",
                ));
            }
            let target = i64::from(*page) + 1;
            if target > pages {
                return Err(error::refused(
                    "page.out_of_range",
                    "Ito's reading position is past the last page Komga has for this book.",
                ));
            }
            let current = book
                .read_progress
                .as_ref()
                .map_or(0, |progress| progress.page);
            if current >= target {
                return Ok(EventOutcome::AlreadyApplied);
            }
            acknowledged(client.set_page(&book.id, target))
        }
        _ => Ok(EventOutcome::Unsupported),
    }
}

/// A write Komga acknowledged. A book Komga declines to complete is unsupported, not failed.
fn acknowledged(result: Result<()>) -> Result<EventOutcome> {
    match result {
        Ok(()) => Ok(EventOutcome::Ok),
        Err(Failure::Other(Error::Unsupported)) => Ok(EventOutcome::Unsupported),
        Err(failure) => Err(failure),
    }
}

fn is_completed(book: &BookDto) -> bool {
    book.read_progress
        .as_ref()
        .is_some_and(|progress| progress.completed)
}

/// The book, freshly read, provided it belongs to the series Ito says it does.
fn owned_book(client: &Client<'_, impl Host>, entry: &EntryRef, key: &str) -> Result<BookDto> {
    let book = client.book(key)?;
    if book.id != key || book.series_id != entry.key {
        return Err(error::refused(
            "chapter.not_in_entry",
            "That chapter isn't part of this title on Komga.",
        ));
    }
    Ok(book)
}

/// Remote state for one series, or for a page of series that have progress.
pub fn pull(host: &impl Host, request: &SyncPullRequest) -> Result<SyncPullResponse> {
    if request.v != 1 || request.limit == 0 || request.topics.contains(&SyncTopic::Unknown) {
        return Err(invalid_request());
    }
    let client = Client::connect(host)?;
    match request.scope {
        PullScope::Entry => {
            let entry = request.entry.as_ref().ok_or_else(invalid_request)?;
            if request.cursor.is_some() || entry.kind != MediaKindWire::Manga {
                return Err(invalid_request());
            }
            let series = client.series(&entry.key)?;
            if series.id != entry.key || series.deleted {
                return Err(Failure::Other(Error::NotFound(
                    "Komga couldn't find that series. It may have been removed.".to_owned(),
                )));
            }
            let books = client.series_books_complete(&series.id)?;
            Ok(response(
                vec![entry_state(&series.id, &books, &request.topics)?],
                None,
            ))
        }
        PullScope::Library => library(&client, request),
        _ => Err(invalid_request()),
    }
}

/// One page of the server's series in title order; those with progress are read in full.
fn library(client: &Client<'_, impl Host>, request: &SyncPullRequest) -> Result<SyncPullResponse> {
    let page: i32 = match request.cursor.as_deref() {
        None => 0,
        Some(cursor) => cursor.parse().map_err(|_| invalid_request())?,
    };
    if page < 0 {
        return Err(invalid_request());
    }
    let size = request.limit.min(SERIES_PER_PULL_PAGE) as i32;
    let series = client.series_page_at(SeriesQuery::All, page, size)?;
    let has_next = series.has_next();
    // A page that promises more and is empty would repeat forever.
    if has_next && series.content.is_empty() {
        return Err(error::unreadable_response());
    }
    let mut entries = Vec::new();
    for series in series.content {
        if series.deleted || series.books_read_count + series.books_in_progress_count <= 0 {
            continue;
        }
        let books = client.series_books_complete(&series.id)?;
        entries.push(entry_state(&series.id, &books, &request.topics)?);
    }
    let next = has_next.then(|| (page + 1).to_string());
    Ok(response(entries, next))
}

fn response(entries: Vec<RemoteEntryState>, next_cursor: Option<String>) -> SyncPullResponse {
    SyncPullResponse {
        v: 1,
        entries,
        next_cursor,
        watermark: None,
        categories: None,
    }
}

/// What Komga holds for each readable book of a series. Library membership and categories are
/// not Komga's to report, so they stay unknown.
fn entry_state(
    series_id: &str,
    books: &[BookDto],
    topics: &[SyncTopic],
) -> Result<RemoteEntryState> {
    let wants_read = topics.contains(&SyncTopic::ReadState);
    let wants_pages = topics.contains(&SyncTopic::PageProgress);
    let chapters: Vec<RemoteChapterState> = books
        .iter()
        .filter(|book| mapping::is_readable(book))
        .map(|book| chapter_state(book, wants_read, wants_pages))
        .collect();
    if chapters.len() > MAX_CHAPTERS {
        return Err(error::refused(
            "series.too_large",
            "This Komga series has more books than Ito can sync at once.",
        ));
    }
    Ok(RemoteEntryState {
        entry: EntryRef {
            kind: MediaKindWire::Manga,
            key: series_id.to_owned(),
        },
        stub: None,
        in_library: None,
        library_added_at_ms: None,
        category_ids: None,
        chapters,
        chapters_complete: true,
    })
}

fn chapter_state(book: &BookDto, wants_read: bool, wants_pages: bool) -> RemoteChapterState {
    let progress = book.read_progress.as_ref();
    // An EPUB read as text pages differently from Komga, so its page is unknown to Ito.
    let paged =
        mapping::chapter_kind(&book.media) == ContentKind::Images && book.media.pages_count > 0;
    let completed = progress.is_some_and(|progress| progress.completed);
    RemoteChapterState {
        key: book.id.clone(),
        number: mapping::chapter_number(book),
        // No progress is how Komga says unread.
        read: wants_read.then_some(completed),
        read_at_ms: wants_read
            .then(|| {
                progress
                    .filter(|progress| progress.completed)
                    .and_then(|progress| time::epoch_seconds(&progress.read_date))
                    .map(|seconds| (seconds * 1000.0) as i64)
            })
            .flatten(),
        last_page: (wants_pages && paged)
            .then(|| progress.and_then(|progress| u32::try_from(progress.page - 1).ok()))
            .flatten(),
        page_count: (wants_pages && paged)
            .then(|| u32::try_from(book.media.pages_count).ok())
            .flatten(),
        bookmarked: None,
    }
}
