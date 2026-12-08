//! Reading progress, Want to Read and collections between Ito and Kavita.
//!
//! A series is the entry and a chapter is the chapter; both keep Kavita's own ids. Read state
//! and page progress sync in both directions. Kavita's per-user *Want to Read* list is Ito's
//! library: adding a title to the library adds it to the list and removing it removes it, and a
//! pull reports whether each series is on the list. Ito's categories map onto the user's own
//! Kavita collections.
//!
//! Kavita has page bookmarks (one per page, per chapter) but Ito's bookmark is one flag per
//! chapter; mapping one onto the other would create or delete page bookmarks the user made
//! themselves, so bookmarks are not synced.
//!
//! Pushes are desired-state writes that are safe to replay. Each one reads the chapter afresh,
//! checks it belongs to the entry Ito named, writes only when the server differs and reads back
//! what it wrote: a write counts only when Kavita's own state shows it, and a read-back that
//! fails after Kavita acknowledged the write leaves the change unconfirmed, not unreachable.
//! A chapter's place (its volume and library) comes from the series' own detail and record:
//! Kavita's `chapter-info` extracts the chapter's archive to answer, which a sync must not
//! cause. Automatic progress
//! never lowers a page and never writes to a chapter that is already read; unread happens only
//! when the user marked a chapter unread in Ito.
//!
//! Collections are per user, and Kavita changes them one series at a time: adding a series
//! merges it into the collection and removing one leaves every other member alone, so the
//! members an account cannot see are never rewritten. A category push touches only the
//! collections the account owns and Ito manages, never removes a series from one Ito does not
//! manage, and never takes a collection's last series (Kavita would delete the collection,
//! which is not Ito's to do).
//!
//! Pulls report what Kavita holds for every chapter of a series, from the one series-detail
//! request, and never an aggregate count. Kavita counts pages read from 0 and a chapter of `n`
//! pages is complete at `n`, so Ito's 0-based page `p` is Kavita's `pageNum` `p`.

use std::collections::{BTreeSet, HashMap, HashSet};

use ito_rs::Error;
use ito_rs::error::ErrorCategory;
use ito_rs::models::ContentKind;
use ito_rs::sync::{
    CategoryModel, EntryRef, ErrorCategoryWire, EventCategory, EventOutcome, MediaKindWire,
    PullScope, ReadOrigin, RemoteCategory, RemoteChapterState, RemoteEntryState, RemoteEntryStub,
    RemoteStatus, SyncEvent, SyncEventResult, SyncInfo, SyncPullRequest, SyncPullResponse,
    SyncPushRequest, SyncPushResponse, SyncTopic,
};
use ito_rs::wire::MAX_CATEGORIES;

use crate::account;
use crate::api::{self, ChapterPlace, Client, SeriesQuery};
use crate::dto::{ChapterDto, CollectionDto, SeriesDetailDto, SeriesDto};
use crate::error::{self, Failure, Result};
use crate::host::Host;
use crate::mapping;
use crate::time;

/// Events per push. Each one costs a few reads and at most one write.
const MAX_EVENTS: u32 = 20;

/// Series fetched for one page of a library pull that reads chapters. Every series with
/// progress costs a request for its chapters, so a page stays well inside the host's limit.
const SERIES_PER_PULL_PAGE: u32 = 20;

/// Series fetched for one page of a library pull that costs no request per series.
const SERIES_PER_LIGHT_PAGE: u32 = 100;

/// Chapters one entry may carry; the wire format refuses more.
const MAX_CHAPTERS: usize = 20_000;

/// The most pages a library pull cursor may name, so a forged one can't ask Kavita for an
/// absurd offset.
const MAX_LIBRARY_PAGE: i32 = 100_000;

/// What the plugin syncs and in which directions.
pub fn info() -> SyncInfo {
    let topics = vec![
        SyncTopic::Library,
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

/// The collections the account owns as Ito's remote categories, by Kavita's own ids. Another
/// user's promoted collection is visible in Kavita but not the account's to change, so it is
/// never a category.
pub fn categories(client: &Client<'_, impl Host>) -> Result<Vec<RemoteCategory>> {
    remote_categories(&client.owned_collections()?)
}

fn remote_categories(collections: &[CollectionDto]) -> Result<Vec<RemoteCategory>> {
    if collections.len() > MAX_CATEGORIES {
        return Err(error::refused(
            "categories.too_many",
            "This Kavita server has more collections than Ito can sync as categories.",
        ));
    }
    Ok(collections
        .iter()
        .map(|collection| RemoteCategory {
            id: collection.id.to_string(),
            name: match collection.title.trim() {
                "" => collection.id.to_string(),
                name => name.to_owned(),
            },
        })
        .collect())
}

/// Applies the events in order and reports each one.
///
/// After the first failure the rest are reported as not attempted, with the category of the
/// failure that blocked them: a write whose outcome is unknown must not be followed by one that
/// depends on its order, and the host retries or pauses them exactly as it does that failure (a
/// network blip retries the batch instead of pausing it).
///
/// # Errors
///
/// Fails for a malformed request, an unusable entry key, or a server that cannot be reached;
/// a failure of one event is reported in its own result instead.
pub fn push(host: &impl Host, request: &SyncPushRequest) -> Result<SyncPushResponse> {
    if request.v != 1
        || request.entry.kind != MediaKindWire::Manga
        || u32::try_from(request.events.len()).map_or(true, |count| count > MAX_EVENTS)
    {
        return Err(invalid_request());
    }
    let series = api::parse_id(&request.entry.key)?;
    let client = Client::connect(host)?;
    let mut results = Vec::with_capacity(request.events.len());
    let mut places = Places::default();
    // The category of the failure that stopped the batch, once there is one.
    let mut blocked: Option<ErrorCategoryWire> = None;
    for envelope in &request.events {
        let result = match &blocked {
            Some(category) => failed(envelope.id, category.clone(), "previous.not_applied"),
            None => match apply(&client, series, &envelope.event, &mut places) {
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
            },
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
        Failure::Rejected(_) | Failure::AdminRequired => "remote.rejected",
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
        "Ito sent Kavita a sync request this plugin can't handle.",
    )
}

fn apply(
    client: &Client<'_, impl Host>,
    series: i64,
    event: &SyncEvent,
    places: &mut Places,
) -> Result<EventOutcome> {
    match event {
        SyncEvent::LibraryAdded { .. } => set_wanted(client, series, true),
        SyncEvent::LibraryRemoved { .. } => set_wanted(client, series, false),
        SyncEvent::ChapterRead {
            chapter,
            read,
            origin,
            ..
        } => {
            let OwnedChapter {
                chapter: current, ..
            } = owned_chapter(client, places, series, &chapter.key)?;
            if *read {
                if mapping::is_complete(&current) {
                    return Ok(EventOutcome::AlreadyApplied);
                }
                client.mark_chapter_read(series, current.id)?;
                return confirmed(client, current.id, mapping::is_complete);
            }
            // Only the user's own unread, never a side effect of marking other chapters.
            if *origin != ReadOrigin::Manual {
                return Ok(EventOutcome::Unsupported);
            }
            if current.pages_read == 0 {
                return Ok(EventOutcome::AlreadyApplied);
            }
            client.mark_chapters_unread(series, &[current.id])?;
            confirmed(client, current.id, |after| after.pages_read == 0)
        }
        SyncEvent::PageProgress {
            chapter,
            page,
            page_count,
            ..
        } => {
            let OwnedChapter {
                chapter: current,
                volume_id,
            } = owned_chapter(client, places, series, &chapter.key)?;
            // An EPUB read as text has its own pages, which are not Kavita's.
            if mapping::chapter_kind(&current) == Some(ContentKind::Text) {
                return Ok(EventOutcome::Unsupported);
            }
            if mapping::is_complete(&current) {
                return Ok(EventOutcome::AlreadyApplied);
            }
            let pages = current.pages;
            // Ito's page numbers follow its own page list, so a different count means this is
            // not the file Ito read.
            if pages <= 0 || page_count.is_some_and(|count| i64::from(count) != pages) {
                return Err(error::refused(
                    "page_count.mismatch",
                    "Kavita's page count for this chapter differs from Ito's. Refresh the title and try again.",
                ));
            }
            let target = i64::from(*page);
            if target >= pages {
                return Err(error::refused(
                    "page.out_of_range",
                    "Ito's reading position is past the last page Kavita has for this chapter.",
                ));
            }
            if current.pages_read >= target {
                return Ok(EventOutcome::AlreadyApplied);
            }
            let place = ChapterPlace {
                series_id: series,
                volume_id,
                library_id: places.library(client, series)?,
            };
            client.save_progress(place, current.id, target)?;
            confirmed(client, current.id, |after| after.pages_read >= target)
        }
        SyncEvent::CategoriesChanged {
            categories,
            managed_remote_ids,
        } => change_categories(client, series, categories, managed_remote_ids.as_deref()),
        _ => Ok(EventOutcome::Unsupported),
    }
}

/// Reads the chapter again and counts the write only if Kavita's state shows it.
fn confirmed(
    client: &Client<'_, impl Host>,
    chapter: i64,
    holds: impl Fn(&ChapterDto) -> bool,
) -> Result<EventOutcome> {
    if holds(&error::after_write(client.chapter(chapter))?) {
        Ok(EventOutcome::Ok)
    } else {
        Err(error::unconfirmed_change())
    }
}

/// What a push learns about where an entry's chapters sit, once: a batch of events for one title
/// would otherwise read the whole series again for each of them.
#[derive(Default)]
struct Places {
    /// The series' chapter ids and the volume each sits in.
    volumes: Option<HashMap<i64, i64>>,
    library: Option<i64>,
}

impl Places {
    /// The volume of `chapter` if it is one of `series`' own chapters, from the series detail.
    fn volume(&mut self, client: &Client<'_, impl Host>, series: i64, chapter: i64) -> Result<i64> {
        if self.volumes.is_none() {
            let detail = client.series_detail(series)?;
            self.volumes = Some(
                mapping::flatten(&detail)
                    .into_iter()
                    .map(|(chapter, _)| (chapter.id, chapter.volume_id))
                    .collect(),
            );
        }
        self.volumes
            .as_ref()
            .and_then(|volumes| volumes.get(&chapter))
            .copied()
            .ok_or_else(|| {
                error::refused(
                    "chapter.not_in_entry",
                    "That chapter isn't part of this title on Kavita.",
                )
            })
    }

    /// The library the series is in, from the series record.
    fn library(&mut self, client: &Client<'_, impl Host>, series: i64) -> Result<i64> {
        if let Some(library) = self.library {
            return Ok(library);
        }
        let library = existing_series(client, series)?.library_id;
        self.library = Some(library);
        Ok(library)
    }
}

/// A chapter of the entry, freshly read, with the volume it sits in.
struct OwnedChapter {
    chapter: ChapterDto,
    volume_id: i64,
}

/// The chapter, freshly read, provided it belongs to the series Ito says it does.
fn owned_chapter(
    client: &Client<'_, impl Host>,
    places: &mut Places,
    series: i64,
    key: &str,
) -> Result<OwnedChapter> {
    let id = api::parse_id(key)?;
    let volume_id = places.volume(client, series, id)?;
    let chapter = client.chapter(id)?;
    if chapter.id != id {
        return Err(error::refused(
            "chapter.not_in_entry",
            "That chapter isn't part of this title on Kavita.",
        ));
    }
    Ok(OwnedChapter { chapter, volume_id })
}

/// The series, provided Kavita has it and this account can see it.
fn existing_series(client: &Client<'_, impl Host>, id: i64) -> Result<SeriesDto> {
    let series = client.series(id)?;
    if series.id != id {
        return Err(Failure::Other(Error::NotFound(
            "Kavita couldn't find that series. It may have been removed.".to_owned(),
        )));
    }
    Ok(series)
}

/// Puts a series on or takes it off the user's Want to Read list, once, and reads the list
/// back. Kavita answers 500 for an id that names no series, so the series is read first.
fn set_wanted(client: &Client<'_, impl Host>, series: i64, want: bool) -> Result<EventOutcome> {
    existing_series(client, series)?;
    if client.is_wanted(series)? == want {
        return Ok(EventOutcome::AlreadyApplied);
    }
    if want {
        client.want(series)?;
    } else {
        client.unwant(series)?;
    }
    if error::after_write(client.is_wanted(series))? == want {
        Ok(EventOutcome::Ok)
    } else {
        Err(error::unconfirmed_change())
    }
}

/// How one collection must change for a series to match the desired categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Add,
    Remove,
}

/// One write the plan settled on: a collection, the title Kavita wants with it, and the change.
struct Step {
    id: i64,
    title: String,
    change: Change,
}

/// Makes the series a member of exactly the desired collections among those Ito manages.
///
/// With `managed` absent nothing is ever removed; a collection outside `managed` is never
/// touched. Every refusal (an unmanaged or unknown collection, a read-only account, a removal
/// that would take a collection's last series, a collection that has gone) is decided from
/// fresh reads before the first write, so a refused event changes nothing. The writes are
/// separate requests, so one that fails after another succeeded leaves the collections partly
/// changed; the error says the outcome is unknown and a replay finishes the job, because each
/// step is planned from what Kavita holds.
fn change_categories(
    client: &Client<'_, impl Host>,
    series: i64,
    desired: &[EventCategory],
    managed: Option<&[String]>,
) -> Result<EventOutcome> {
    existing_series(client, series)?;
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
            "Ito asked for a Kavita collection it doesn't manage.",
        ));
    }
    let owned = client.owned_collections()?;
    let owned_ids: BTreeSet<String> = owned
        .iter()
        .map(|collection| collection.id.to_string())
        .collect();
    if !desired.iter().all(|id| owned_ids.contains(*id)) {
        return Err(error::refused(
            "category.unknown",
            "A Kavita collection Ito asked for doesn't exist or isn't one this account owns.",
        ));
    }
    let member_of: HashSet<i64> = client
        .owned_collections_of(series)?
        .iter()
        .map(|collection| collection.id)
        .collect();

    let mut plan: Vec<(&CollectionDto, Change)> = Vec::new();
    for collection in &owned {
        let id = collection.id.to_string();
        let member = member_of.contains(&collection.id);
        let wanted = desired.contains(id.as_str());
        let change = if wanted && !member {
            Some(Change::Add)
        } else if member
            && !wanted
            && managed
                .as_ref()
                .is_some_and(|managed| managed.contains(id.as_str()))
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
    if !account::access(client)?.may_edit_lists() {
        return Err(error::refused(
            "account.read_only",
            "Changing Kavita collections needs an account that isn't read-only.",
        ));
    }
    // Everything that can refuse is settled here, from reads made just now. The title is read
    // too: Kavita insists on one when a series is removed.
    let mut steps = Vec::with_capacity(plan.len());
    for (collection, change) in plan {
        let fresh = client.collection(collection.id)?;
        let present = client.collection_series_ids(fresh.id)?.contains(&series);
        match (change, present) {
            (Change::Add, true) | (Change::Remove, false) => {}
            // Kavita deletes a collection that loses its last series, which is never Ito's to do.
            (Change::Remove, true) if fresh.item_count <= 1 => {
                return Err(error::refused(
                    "collection.would_be_empty",
                    "Kavita deletes a collection that loses its last series. Remove the collection in Kavita instead.",
                ));
            }
            (change, _) => steps.push(Step {
                id: fresh.id,
                title: match fresh.title.trim() {
                    "" => "Collection".to_owned(),
                    title => title.to_owned(),
                },
                change,
            }),
        }
    }
    if steps.is_empty() {
        return Ok(EventOutcome::AlreadyApplied);
    }
    for step in &steps {
        match step.change {
            Change::Add => client.add_to_collection(step.id, &step.title, series)?,
            Change::Remove => client.remove_from_collection(step.id, &step.title, series)?,
        }
        let after = error::after_write(client.collection_series_ids(step.id))?.contains(&series);
        if after != (step.change == Change::Add) {
            return Err(error::unconfirmed_change());
        }
    }
    Ok(EventOutcome::Ok)
}

/// Which parts of an entry a pull was asked for.
struct Wants {
    chapters: bool,
    categories: bool,
    library: bool,
}

impl Wants {
    fn of(topics: &[SyncTopic]) -> Self {
        Self {
            chapters: topics.contains(&SyncTopic::ReadState)
                || topics.contains(&SyncTopic::PageProgress),
            categories: topics.contains(&SyncTopic::Categories),
            library: topics.contains(&SyncTopic::Library),
        }
    }
}

/// Remote state for one series, or for a page of series.
///
/// # Errors
///
/// Fails for a malformed request, or when Kavita cannot be read completely: a partial listing
/// is never returned as if it were whole.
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
            let id = api::parse_id(&entry.key)?;
            let series = existing_series(&client, id)?;
            let status = client.series_metadata(id)?.publication_status;
            let detail = wants
                .chapters
                .then(|| client.series_detail(id))
                .transpose()?;
            let category_ids = wants
                .categories
                .then(|| client.owned_collections_of(id))
                .transpose()?
                .map(|collections| collections.iter().map(|c| c.id.to_string()).collect());
            let in_library = wants.library.then(|| client.is_wanted(id)).transpose()?;
            let categories = wants.categories.then(|| categories(&client)).transpose()?;
            let state = entry_state(
                &series,
                mapping::remote_status_for(status),
                detail.as_ref(),
                category_ids,
                in_library,
                &request.topics,
            )?;
            Ok(response(vec![state], None, categories))
        }
        PullScope::Library => library(&client, request),
        _ => Err(invalid_request()),
    }
}

/// One page of the server's series in name order. Each carries whether it is on Want to Read
/// and its collections when those are wanted; those with progress are also read in full when
/// chapters are.
///
/// Pages are independent requests and the plugin keeps nothing between them, and a cursor can
/// hold no more than a short id, so the collections' members and the Want to Read list are read
/// again for every page. That is a request per collection and per 500 listed series on each
/// page, never one per series. The number of collections is checked first, so a user with more
/// than Ito can hold costs nothing but the one request that says so.
fn library(client: &Client<'_, impl Host>, request: &SyncPullRequest) -> Result<SyncPullResponse> {
    let wants = Wants::of(&request.topics);
    let per_page = if wants.chapters {
        SERIES_PER_PULL_PAGE
    } else {
        SERIES_PER_LIGHT_PAGE
    };
    let Window { page, size } = Window::parse(request.cursor.as_deref(), request.limit, per_page)?;

    let owned = wants
        .categories
        .then(|| client.owned_collections())
        .transpose()?;
    let categories = owned.as_deref().map(remote_categories).transpose()?;
    let mut membership: HashMap<i64, Vec<String>> = HashMap::new();
    for collection in owned.iter().flatten() {
        for series_id in client.collection_series_ids(collection.id)? {
            membership
                .entry(series_id)
                .or_default()
                .push(collection.id.to_string());
        }
    }
    let wanted = wants
        .library
        .then(|| client.want_to_read_ids())
        .transpose()?;

    let batch = client.series_page(SeriesQuery::All, page, size)?;
    let has_next = batch.has_next();
    // A page that promises more and is empty would repeat forever.
    if has_next && batch.items.is_empty() {
        return Err(error::unreadable_response());
    }
    let mut entries = Vec::new();
    for series in &batch.items {
        let reads_chapters = wants.chapters && series.pages_read > 0;
        if !reads_chapters && !wants.categories && !wants.library {
            continue;
        }
        let detail = reads_chapters
            .then(|| client.series_detail(series.id))
            .transpose()?;
        let category_ids = wants.categories.then(|| {
            let mut ids = membership.get(&series.id).cloned().unwrap_or_default();
            ids.sort();
            ids
        });
        let in_library = wanted.as_ref().map(|wanted| wanted.contains(&series.id));
        entries.push(entry_state(
            series,
            RemoteStatus::Unknown,
            detail.as_ref(),
            category_ids,
            in_library,
            &request.topics,
        )?);
    }
    let next = has_next.then(|| format!("{}:{size}", page + 1));
    Ok(response(entries, next, categories))
}

/// Where a page of a library pull starts. The cursor carries the size with the page, so the
/// pages keep lining up even if the host later asks for a different `limit`.
struct Window {
    /// Counted from 1, as Kavita counts.
    page: i32,
    size: i32,
}

impl Window {
    /// The first page for no cursor, at the host's `limit` (at most `per_page`); otherwise the
    /// page and size the cursor names, which must be ones this pull could have produced.
    fn parse(cursor: Option<&str>, limit: u32, per_page: u32) -> Result<Self> {
        let (page, size) = match cursor {
            None => (1, limit.min(per_page)),
            Some(cursor) => {
                let (page, size) = cursor.split_once(':').ok_or_else(invalid_request)?;
                (
                    page.parse().map_err(|_| invalid_request())?,
                    size.parse().map_err(|_| invalid_request())?,
                )
            }
        };
        if !(1..=MAX_LIBRARY_PAGE).contains(&page) || !(1..=per_page).contains(&size) {
            return Err(invalid_request());
        }
        Ok(Self {
            page,
            size: i32::try_from(size).map_err(|_| invalid_request())?,
        })
    }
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

/// What Kavita holds for a series. `detail` is every chapter when chapters were read, and
/// `None` when they were not, which makes the chapter list unknown rather than empty. When the
/// list was not asked for, `in_library` and the categories are unknown too.
fn entry_state(
    series: &SeriesDto,
    status: RemoteStatus,
    detail: Option<&SeriesDetailDto>,
    category_ids: Option<Vec<String>>,
    in_library: Option<bool>,
    topics: &[SyncTopic],
) -> Result<RemoteEntryState> {
    let wants_read = topics.contains(&SyncTopic::ReadState);
    let wants_pages = topics.contains(&SyncTopic::PageProgress);
    let chapters: Vec<RemoteChapterState> = detail
        .map(|detail| {
            mapping::flatten(detail)
                .into_iter()
                .filter_map(|(chapter, _)| {
                    let kind = mapping::chapter_kind(chapter)?;
                    Some(chapter_state(chapter, kind, wants_read, wants_pages))
                })
                .collect()
        })
        .unwrap_or_default();
    if chapters.len() > MAX_CHAPTERS {
        return Err(error::refused(
            "series.too_large",
            "This Kavita series has more chapters than Ito can sync at once.",
        ));
    }
    Ok(RemoteEntryState {
        entry: EntryRef {
            kind: MediaKindWire::Manga,
            key: series.id.to_string(),
        },
        stub: Some(RemoteEntryStub {
            title: mapping::series_title(series),
            cover: Some(mapping::cover_url(series.id)),
            status,
        }),
        in_library,
        // Kavita does not say when a series was put on the list.
        library_added_at_ms: None,
        category_ids,
        chapters,
        chapters_complete: detail.is_some(),
    })
}

fn chapter_state(
    chapter: &ChapterDto,
    kind: ContentKind,
    wants_read: bool,
    wants_pages: bool,
) -> RemoteChapterState {
    let complete = mapping::is_complete(chapter);
    // An EPUB read as text pages differently from Kavita, so its page is unknown to Ito.
    let paged = kind == ContentKind::Images;
    RemoteChapterState {
        key: chapter.id.to_string(),
        number: mapping::chapter_number(chapter),
        // Nothing read is how Kavita says unread.
        read: wants_read.then_some(complete),
        read_at_ms: wants_read
            .then(|| {
                time::epoch_seconds_if_set(&chapter.last_reading_progress_utc)
                    .filter(|_| complete)
                    .map(|seconds| (seconds * 1000.0) as i64)
            })
            .flatten(),
        // Pages are counted from 0 and a finished chapter rests on its last page.
        last_page: (wants_pages && paged && chapter.pages_read > 0)
            .then(|| u32::try_from(chapter.pages_read.min(chapter.pages - 1)).ok())
            .flatten(),
        page_count: (wants_pages && paged)
            .then(|| u32::try_from(chapter.pages).ok())
            .flatten(),
        bookmarked: None,
    }
}
