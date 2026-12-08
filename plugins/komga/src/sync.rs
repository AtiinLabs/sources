//! Reading progress and categories between Ito and Komga.
//!
//! Komga has no library membership or bookmarks that map onto Ito's, so those stay unknown.
//! Read state and page progress sync in both directions, and Ito's categories map onto Komga's
//! collections. A series is the entry and a book is the chapter; both keep Komga's own ids.
//!
//! Pushes are desired-state writes that are safe to replay. Each one reads the book afresh,
//! checks it belongs to the entry Ito named, and writes only when the server differs. A write
//! counts only when Komga acknowledges it with its documented empty 204. Automatic progress
//! never lowers a page and never writes to a book that is already read; unread happens only
//! when the user marked a chapter unread in Ito.
//!
//! Collections are shared by every user and only administrators may change them. Komga's
//! collection update replaces the whole member list, so a category push re-reads the collection
//! right before it writes, never rewrites one that hides members from this account, never
//! removes a series from a collection Ito does not manage, and never empties a collection
//! (Komga refuses that, and deleting a collection is not Ito's to do).
//!
//! Pulls report what Komga holds for every book of a series, one request per series, never the
//! aggregate counts and never an entity timestamp (a book's own `lastModified` does not move
//! when progress does). Pages are 1-based in Komga and 0-based in Ito.

use std::collections::{BTreeSet, HashMap};

use ito_rs::Error;
use ito_rs::error::ErrorCategory;
use ito_rs::models::ContentKind;
use ito_rs::sync::{
    CategoryModel, EntryRef, ErrorCategoryWire, EventCategory, EventOutcome, MediaKindWire,
    PullScope, ReadOrigin, RemoteCategory, RemoteChapterState, RemoteEntryState, RemoteEntryStub,
    SyncEvent, SyncEventResult, SyncInfo, SyncPullRequest, SyncPullResponse, SyncPushRequest,
    SyncPushResponse, SyncTopic,
};
use ito_rs::wire::MAX_CATEGORIES;

use crate::account::{self, Access};
use crate::api::{Client, SeriesQuery};
use crate::dto::{BookDto, CollectionDto, SeriesDto};
use crate::error::{self, Failure, Result};
use crate::host::Host;
use crate::mapping;
use crate::time;

/// Events per push. Each one costs a read and at most one write.
const MAX_EVENTS: u32 = 20;

/// Series fetched for one page of a library pull that reads books. Every series with progress
/// costs a request for its books, so a page stays well inside the host's time limit.
const SERIES_PER_PULL_PAGE: u32 = 20;

/// Series fetched for one page of a library pull that only reads collection membership, which
/// costs no request per series.
const SERIES_PER_CATEGORY_PAGE: u32 = 100;

/// Books one entry may carry; the wire format refuses more.
const MAX_CHAPTERS: usize = 20_000;

/// What the plugin syncs and in which directions.
pub fn info() -> SyncInfo {
    let topics = vec![
        SyncTopic::Categories,
        SyncTopic::ReadState,
        SyncTopic::PageProgress,
    ];
    SyncInfo {
        v: 1,
        push_topics: topics.clone(),
        pull_topics: topics,
        pull_scopes: vec![PullScope::Entry, PullScope::Library],
        kinds: vec![MediaKindWire::Manga],
        categories: CategoryModel::Remote,
        max_events_per_push: Some(MAX_EVENTS),
    }
}

/// Komga's collections as Ito's remote categories, by Komga's own ids.
pub fn categories(client: &Client<'_, impl Host>) -> Result<Vec<RemoteCategory>> {
    remote_categories(&client.collections()?)
}

fn remote_categories(collections: &[CollectionDto]) -> Result<Vec<RemoteCategory>> {
    if collections.len() > MAX_CATEGORIES {
        return Err(error::refused(
            "categories.too_many",
            "This Komga server has more collections than Ito can sync as categories.",
        ));
    }
    Ok(collections
        .iter()
        .map(|collection| RemoteCategory {
            id: collection.id.clone(),
            name: match collection.name.trim() {
                "" => collection.id.clone(),
                name => name.to_owned(),
            },
        })
        .collect())
}

/// Applies the events in order and reports each one.
///
/// After the first failure the rest are reported as not attempted, with the blocking failure's
/// category and the code `previous.not_applied`: a write whose outcome is unknown must not be
/// followed by one that depends on its order, and a later replay settles them all. Carrying the
/// category keeps the host from treating a skipped event as a failure of its own kind (a
/// retryable network error must not turn into a pause).
pub fn push(host: &impl Host, request: &SyncPushRequest) -> Result<SyncPushResponse> {
    if request.v != 1
        || request.entry.kind != MediaKindWire::Manga
        || request.events.len() > MAX_EVENTS as usize
    {
        return Err(invalid_request());
    }
    let client = Client::connect(host)?;
    let mut results = Vec::with_capacity(request.events.len());
    // The category of the first failure, once there is one.
    let mut blocked: Option<ErrorCategoryWire> = None;
    for envelope in &request.events {
        let result = if let Some(category) = &blocked {
            failed(envelope.id, category.clone(), "previous.not_applied")
        } else {
            match apply(&client, &request.entry, &envelope.event) {
                Ok(outcome) => SyncEventResult {
                    id: envelope.id,
                    outcome,
                    category: None,
                    code: None,
                },
                Err(failure) => {
                    let (category, code) = classify(failure);
                    blocked = Some(category.clone());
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
        SyncEvent::CategoriesChanged {
            categories,
            managed_remote_ids,
        } => change_categories(client, entry, categories, managed_remote_ids.as_deref()),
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

/// How one collection must change for a series to match the desired categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Add,
    Remove,
}

/// Makes the series a member of exactly the desired collections among those Ito manages.
///
/// With `managed` absent nothing is ever removed; a collection outside `managed` is never
/// touched. Every refusal is decided before the first write, so a refused event changes nothing.
/// The writes are separate requests, so one that fails after another succeeded leaves the
/// collections partly changed; the error says the outcome is unknown and a replay finishes the
/// job, because each step re-reads before it writes.
fn change_categories(
    client: &Client<'_, impl Host>,
    entry: &EntryRef,
    desired: &[EventCategory],
    managed: Option<&[String]>,
) -> Result<EventOutcome> {
    let series = client.series(&entry.key)?;
    if series.id != entry.key || series.deleted {
        return Err(Failure::Other(Error::NotFound(
            "Komga couldn't find that series. It may have been removed.".to_owned(),
        )));
    }
    // A category Ito has not mapped to a collection has no remote id and nothing to do here.
    let desired: BTreeSet<&str> = desired
        .iter()
        .filter_map(|category| category.remote_id.as_deref())
        .collect();
    let managed: Option<BTreeSet<&str>> =
        managed.map(|ids| ids.iter().map(String::as_str).collect());
    if managed
        .as_ref()
        .is_some_and(|managed| !desired.is_subset(managed))
    {
        return Err(error::refused(
            "category.unmanaged",
            "Ito asked for a Komga collection it doesn't manage.",
        ));
    }
    let collections = client.collections()?;
    let known: BTreeSet<&str> = collections
        .iter()
        .map(|collection| collection.id.as_str())
        .collect();
    if !desired.is_subset(&known) {
        return Err(error::refused(
            "category.unknown",
            "A Komga collection Ito asked for doesn't exist or isn't visible to this account.",
        ));
    }

    let mut plan: Vec<(&CollectionDto, Change)> = Vec::new();
    for collection in &collections {
        let id = collection.id.as_str();
        let member = collection.series_ids.contains(&series.id);
        let wanted = desired.contains(id);
        let change = if wanted && !member {
            Some(Change::Add)
        } else if member && !wanted && managed.as_ref().is_some_and(|managed| managed.contains(id))
        {
            Some(Change::Remove)
        } else {
            None
        };
        if let Some(change) = change {
            plan.push((collection, change));
        }
    }
    if plan.is_empty() {
        return Ok(EventOutcome::AlreadyApplied);
    }
    if account::access(client)? == Access::Standard {
        return Err(error::refused(
            "account.not_admin",
            "Changing Komga collections needs an administrator account.",
        ));
    }
    for (collection, change) in &plan {
        next_members(collection, &series.id, *change)?;
    }

    let mut changed = false;
    for (collection, change) in plan {
        // The update replaces every member, so the list sent is built from a read made just now.
        let fresh = client.collection(&collection.id)?;
        let Some(members) = next_members(&fresh, &series.id, change)? else {
            continue;
        };
        client.set_collection_series(&fresh.id, &members)?;
        // Komga acknowledged the write, so whatever stops the read that checks it (a dropped
        // connection, a 5xx, an unreadable body) leaves the outcome unknown, not the request
        // failed: the host must not be told Komga is unreachable or the write was not made.
        let confirmed = client
            .collection(&fresh.id)
            .is_ok_and(|after| !after.filtered && same_members(&after.series_ids, &members));
        if !confirmed {
            return Err(error::unconfirmed_change());
        }
        changed = true;
    }
    Ok(if changed {
        EventOutcome::Ok
    } else {
        EventOutcome::AlreadyApplied
    })
}

/// The member list a collection needs after `change`, or `None` when it already matches.
fn next_members(
    collection: &CollectionDto,
    series_id: &str,
    change: Change,
) -> Result<Option<Vec<String>>> {
    // A replacement built from a partial view would delete the members this account can't see.
    if collection.filtered {
        return Err(error::refused(
            "collection.partly_hidden",
            "Komga hides some series of this collection from this account, so Ito won't rewrite it.",
        ));
    }
    let member = collection.series_ids.iter().any(|id| id == series_id);
    match (change, member) {
        (Change::Add, true) | (Change::Remove, false) => Ok(None),
        (Change::Add, false) => {
            let mut members = collection.series_ids.clone();
            members.push(series_id.to_owned());
            Ok(Some(members))
        }
        (Change::Remove, true) => {
            let members: Vec<String> = collection
                .series_ids
                .iter()
                .filter(|id| *id != series_id)
                .cloned()
                .collect();
            if members.is_empty() {
                return Err(error::refused(
                    "collection.would_be_empty",
                    "Komga can't leave a collection empty. Remove the collection in Komga instead.",
                ));
            }
            Ok(Some(members))
        }
    }
}

fn same_members(left: &[String], right: &[String]) -> bool {
    let set = |ids: &[String]| -> BTreeSet<String> { ids.iter().cloned().collect() };
    left.len() == right.len() && set(left) == set(right)
}

/// Which parts of an entry a pull was asked for.
struct Wants {
    chapters: bool,
    categories: bool,
}

impl Wants {
    fn of(topics: &[SyncTopic]) -> Self {
        Self {
            chapters: topics.contains(&SyncTopic::ReadState)
                || topics.contains(&SyncTopic::PageProgress),
            categories: topics.contains(&SyncTopic::Categories),
        }
    }
}

/// Remote state for one series, or for a page of series.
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
            let wants = Wants::of(&request.topics);
            let series = client.series(&entry.key)?;
            if series.id != entry.key || series.deleted {
                return Err(Failure::Other(Error::NotFound(
                    "Komga couldn't find that series. It may have been removed.".to_owned(),
                )));
            }
            let books = wants
                .chapters
                .then(|| client.series_books_complete(&series.id))
                .transpose()?;
            let collections = wants.categories.then(|| client.collections()).transpose()?;
            let category_ids = collections.as_deref().map(|collections| {
                collections
                    .iter()
                    .filter(|collection| collection.series_ids.contains(&series.id))
                    .map(|collection| collection.id.clone())
                    .collect()
            });
            let state = entry_state(&series, books.as_deref(), category_ids, &request.topics)?;
            let categories = collections.as_deref().map(remote_categories).transpose()?;
            Ok(response(vec![state], None, categories))
        }
        PullScope::Library => library(&client, request),
        _ => Err(invalid_request()),
    }
}

/// One page of the server's series in title order. Each carries its collections when
/// categories are wanted; those with progress are also read in full when chapters are.
fn library(client: &Client<'_, impl Host>, request: &SyncPullRequest) -> Result<SyncPullResponse> {
    let page: i32 = match request.cursor.as_deref() {
        None => 0,
        Some(cursor) => cursor.parse().map_err(|_| invalid_request())?,
    };
    if page < 0 {
        return Err(invalid_request());
    }
    let wants = Wants::of(&request.topics);
    let per_page = if wants.chapters {
        SERIES_PER_PULL_PAGE
    } else {
        SERIES_PER_CATEGORY_PAGE
    };
    let size = request.limit.min(per_page) as i32;
    let collections = wants.categories.then(|| client.collections()).transpose()?;
    let mut membership: HashMap<&str, Vec<String>> = HashMap::new();
    for collection in collections.iter().flatten() {
        for series_id in &collection.series_ids {
            membership
                .entry(series_id.as_str())
                .or_default()
                .push(collection.id.clone());
        }
    }
    let series = client.series_page_at(SeriesQuery::All, page, size)?;
    let has_next = series.has_next();
    // A page that promises more and is empty would repeat forever.
    if has_next && series.content.is_empty() {
        return Err(error::unreadable_response());
    }
    let mut entries = Vec::new();
    for series in series.content {
        if series.deleted {
            continue;
        }
        let has_progress = series.books_read_count + series.books_in_progress_count > 0;
        let reads_books = wants.chapters && has_progress;
        if !reads_books && !wants.categories {
            continue;
        }
        let books = reads_books
            .then(|| client.series_books_complete(&series.id))
            .transpose()?;
        let category_ids = wants.categories.then(|| {
            membership
                .get(series.id.as_str())
                .cloned()
                .unwrap_or_default()
        });
        entries.push(entry_state(
            &series,
            books.as_deref(),
            category_ids,
            &request.topics,
        )?);
    }
    let next = has_next.then(|| (page + 1).to_string());
    let categories = collections.as_deref().map(remote_categories).transpose()?;
    Ok(response(entries, next, categories))
}

fn response(
    entries: Vec<RemoteEntryState>,
    next_cursor: Option<String>,
    categories: Option<Vec<RemoteCategory>>,
) -> SyncPullResponse {
    SyncPullResponse {
        v: 1,
        entries,
        next_cursor,
        watermark: None,
        categories,
    }
}

/// What Komga holds for a series. `books` is every book when chapters were read, and `None`
/// when they were not, which makes the chapter list unknown rather than empty. Library
/// membership is not Komga's to report, so it stays unknown.
fn entry_state(
    series: &SeriesDto,
    books: Option<&[BookDto]>,
    category_ids: Option<Vec<String>>,
    topics: &[SyncTopic],
) -> Result<RemoteEntryState> {
    let wants_read = topics.contains(&SyncTopic::ReadState);
    let wants_pages = topics.contains(&SyncTopic::PageProgress);
    let chapters: Vec<RemoteChapterState> = books
        .unwrap_or_default()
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
            key: series.id.clone(),
        },
        stub: Some(RemoteEntryStub {
            title: mapping::series_title(series).to_owned(),
            cover: Some(mapping::cover_url(&series.id)),
            status: mapping::remote_status_for(&series.metadata.status),
        }),
        in_library: None,
        library_added_at_ms: None,
        category_ids,
        chapters,
        chapters_complete: books.is_some(),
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
