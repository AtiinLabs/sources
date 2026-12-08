//! Desired-state sync with fresh ownership checks and explicit remote acknowledgments.

use std::collections::BTreeSet;

use ito_rs::sync::{
    CategoryModel, EntryRef, ErrorCategoryWire, EventOutcome, MediaKindWire, PullScope, ReadOrigin,
    RemoteCategory, RemoteChapterState, RemoteEntryState, RemoteEntryStub, RemoteStatus, SyncEvent,
    SyncEventResult, SyncInfo, SyncPullRequest, SyncPullResponse, SyncPushRequest,
    SyncPushResponse, SyncTopic,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api19::{self, ChapterState, Connection, MangaState};
use crate::error::{Failure, Result};
use crate::gql::Client;
use crate::host::Host;

const CATEGORY_QUERY: &str = "query PlatformCategoryList{categories(first:257,order:[{by:ORDER}]){totalCount pageInfo{hasNextPage endCursor} nodes{id name}}}";
/// A bounded chapter chunk keeps even a large server library below the wire envelope ceiling.
const CHAPTER_CHUNK: usize = 2000;

pub fn info() -> SyncInfo {
    let topics = vec![
        SyncTopic::Library,
        SyncTopic::Categories,
        SyncTopic::ReadState,
        SyncTopic::PageProgress,
        SyncTopic::Bookmarks,
    ];
    SyncInfo {
        v: 1,
        push_topics: topics.clone(),
        pull_topics: topics,
        pull_scopes: vec![PullScope::Entry, PullScope::Library],
        kinds: vec![MediaKindWire::Manga],
        categories: CategoryModel::Remote,
        max_events_per_push: Some(100),
    }
}

pub fn categories<H: Host>(client: &Client<'_, H>) -> Result<Vec<RemoteCategory>> {
    let value = api19::query(client, CATEGORY_QUERY, json!({}))?;
    let connection: Connection<api19::Category> = api19::field(value, "categories")?;
    api19::complete(&connection)?;
    let categories: Vec<_> = connection
        .nodes
        .into_iter()
        .filter(|c| c.id != 0)
        .map(|c| RemoteCategory {
            id: c.id.to_string(),
            name: c.name,
        })
        .collect();
    api19::require(categories.len() <= 256)?;
    Ok(categories)
}

pub fn push<H: Host>(host: &H, request: &SyncPushRequest) -> Result<SyncPushResponse> {
    api19::require(request.v == 1 && request.events.len() <= 100)?;
    let client = Client::connect(host)?;
    let mut results = Vec::with_capacity(request.events.len());
    let mut blocked = false;
    for envelope in &request.events {
        if blocked {
            results.push(SyncEventResult {
                id: envelope.id,
                outcome: EventOutcome::Error,
                category: Some(ErrorCategoryWire::Other),
                code: Some("previous.outcome_unknown".into()),
            });
            continue;
        }
        let result = apply(&client, &request.entry, &envelope.event);
        let (outcome, category, code) = match result {
            Ok(outcome) => (outcome, None, None),
            Err(error) => {
                // Never replay or continue a batch after an unacknowledged mutation.
                blocked = true;
                let category = match error {
                    Failure::Unauthorized | Failure::LoginRejected | Failure::RequiresLogin => {
                        ErrorCategoryWire::Unauthorized
                    }
                    Failure::NotConfigured | Failure::MissingCredentials => {
                        ErrorCategoryWire::NeedsSetup
                    }
                    Failure::TitleNotFound | Failure::ChapterNotFound => {
                        ErrorCategoryWire::NotFound
                    }
                    Failure::Unreachable => ErrorCategoryWire::Network,
                    Failure::ServerError { .. } => ErrorCategoryWire::Server,
                    _ => ErrorCategoryWire::Other,
                };
                (
                    EventOutcome::Error,
                    Some(category),
                    Some("remote.not_acknowledged".into()),
                )
            }
        };
        results.push(SyncEventResult {
            id: envelope.id,
            outcome,
            category,
            code,
        });
    }
    Ok(SyncPushResponse { v: 1, results })
}

fn apply<H: Host>(
    client: &Client<'_, H>,
    entry: &EntryRef,
    event: &SyncEvent,
) -> Result<EventOutcome> {
    match event {
        SyncEvent::LibraryAdded { .. } | SyncEvent::LibraryRemoved { .. } => {
            let current = api19::manga(client, entry)?;
            let desired = matches!(event, SyncEvent::LibraryAdded { .. });
            if current.in_library == desired {
                return Ok(EventOutcome::AlreadyApplied);
            }
            let value = api19::mutate(
                client,
                api19::UPDATE_MEMBERSHIP,
                json!({"id":current.id,"patch":{"inLibrary":desired}}),
            )?;
            let manga = api19::object(api19::object(&value, "updateManga")?, "manga")?;
            api19::require(
                api19::int(manga, "id")? == current.id
                    && api19::boolean(manga, "inLibrary")? == desired,
            )?;
            Ok(EventOutcome::Ok)
        }
        SyncEvent::CategoriesChanged {
            categories: desired,
            managed_remote_ids,
        } => {
            let state = api19::manga(client, entry)?;
            let desired = desired
                .iter()
                .filter_map(|c| c.remote_id.as_deref())
                .map(api19::decimal)
                .collect::<Result<BTreeSet<_>>>()?;
            let managed = managed_remote_ids
                .as_ref()
                .map(|ids| {
                    ids.iter()
                        .map(|id| api19::decimal(id))
                        .collect::<Result<BTreeSet<_>>>()
                })
                .transpose()?;
            change_categories(client, &state, &desired, managed.as_ref())
        }
        SyncEvent::ChapterRead {
            chapter,
            read,
            origin,
            ..
        } => {
            if !matches!(origin, ReadOrigin::Manual | ReadOrigin::MarkPrevious) {
                return Ok(EventOutcome::Unsupported);
            }
            let state = api19::chapter(client, entry, &chapter.key)?;
            if state.is_read == *read {
                return Ok(EventOutcome::AlreadyApplied);
            }
            let acknowledged = update_chapter(client, &state, json!({"isRead":read}))?;
            api19::require(acknowledged.is_read == *read)?;
            Ok(EventOutcome::Ok)
        }
        SyncEvent::Bookmark {
            chapter,
            bookmarked,
            ..
        } => {
            let state = api19::chapter(client, entry, &chapter.key)?;
            if state.is_bookmarked == *bookmarked {
                return Ok(EventOutcome::AlreadyApplied);
            }
            let acknowledged = update_chapter(client, &state, json!({"isBookmarked":bookmarked}))?;
            api19::require(acknowledged.is_bookmarked == *bookmarked)?;
            Ok(EventOutcome::Ok)
        }
        SyncEvent::PageProgress { chapter, page, .. } => {
            let mut state = api19::chapter(client, entry, &chapter.key)?;
            if state.is_read {
                return Ok(EventOutcome::AlreadyApplied);
            }
            if state.page_count == -1 {
                let data = api19::mutate(
                    client,
                    "mutation PlatformProgressPages($input:FetchChapterPagesInput!){fetchChapterPages(input:$input){chapter{id mangaId pageCount}}}",
                    json!({"chapterId":state.id}),
                )?;
                let fetched = api19::object(api19::object(&data, "fetchChapterPages")?, "chapter")?;
                api19::require(
                    api19::int(fetched, "id")? == state.id
                        && api19::int(fetched, "mangaId")? == state.manga_id,
                )?;
                // Fetching pages can clamp server progress; re-read ownership and actual
                // state before deciding whether an automatic write is necessary.
                state = api19::chapter(client, entry, &chapter.key)?;
            }
            // Completed chapters never receive automatic page writes. Page 0 is real.
            if state.is_read || i32::try_from(*page).is_ok_and(|p| p <= state.last_page_read) {
                return Ok(EventOutcome::AlreadyApplied);
            }
            api19::require(
                state.page_count > 0
                    && *page < u32::try_from(state.page_count).map_err(|_| Failure::Unreadable)?,
            )?;
            let page = i32::try_from(*page).map_err(|_| Failure::InvalidLink)?;
            let acknowledged = update_chapter(client, &state, json!({"lastPageRead":page}))?;
            api19::require(
                acknowledged.last_page_read >= page && acknowledged.is_read == state.is_read,
            )?;
            Ok(EventOutcome::Ok)
        }
        _ => Ok(EventOutcome::Unsupported),
    }
}

pub fn update_chapter<H: Host>(
    client: &Client<'_, H>,
    state: &ChapterState,
    patch: Value,
) -> Result<ChapterState> {
    let value = api19::mutate(
        client,
        api19::UPDATE_CHAPTER,
        json!({"id":state.id,"patch":patch}),
    )?;
    let acknowledged: ChapterState = api19::decode(value["updateChapter"]["chapter"].clone())?;
    api19::require(acknowledged.id == state.id && acknowledged.manga_id == state.manga_id)?;
    Ok(acknowledged)
}

pub fn change_categories<H: Host>(
    client: &Client<'_, H>,
    state: &MangaState,
    desired: &BTreeSet<i32>,
    managed: Option<&BTreeSet<i32>>,
) -> Result<EventOutcome> {
    api19::require(
        !desired.contains(&0) && managed.is_none_or(|m| !m.contains(&0) && desired.is_subset(m)),
    )?;
    let known: BTreeSet<_> = categories(client)?
        .into_iter()
        .map(|c| api19::decimal(&c.id))
        .collect::<Result<_>>()?;
    api19::require(desired.is_subset(&known))?;
    let current: BTreeSet<_> = state
        .categories
        .nodes
        .iter()
        .map(|c| c.id)
        .filter(|id| *id != 0)
        .collect();
    let add: Vec<_> = desired.difference(&current).copied().collect();
    let remove: Vec<_> = current
        .iter()
        .filter(|id| managed.is_some_and(|m| m.contains(id)) && !desired.contains(id))
        .copied()
        .collect();
    if add.is_empty() && remove.is_empty() {
        return Ok(EventOutcome::AlreadyApplied);
    }
    let expected: BTreeSet<_> = current
        .iter()
        .copied()
        .filter(|id| !remove.contains(id))
        .chain(add.iter().copied())
        .collect();
    let value = api19::mutate(
        client,
        api19::UPDATE_CATEGORIES,
        json!({"id":state.id,"patch":{"addToCategories":add,"removeFromCategories":remove}}),
    )?;
    let manga = api19::object(api19::object(&value, "updateMangaCategories")?, "manga")?;
    api19::require(api19::int(manga, "id")? == state.id)?;
    let acknowledged: Connection<api19::Category> = api19::decode(manga["categories"].clone())?;
    api19::complete(&acknowledged)?;
    let acknowledged: BTreeSet<_> = acknowledged
        .nodes
        .iter()
        .map(|c| c.id)
        .filter(|id| *id != 0)
        .collect();
    api19::require(acknowledged == expected)?;
    Ok(EventOutcome::Ok)
}

#[derive(Default, Serialize, Deserialize)]
struct Cursor {
    after: Option<String>,
    chapter_after: Option<String>,
    entry_key: Option<String>,
}

pub fn pull<H: Host>(host: &H, request: &SyncPullRequest) -> Result<SyncPullResponse> {
    api19::require(
        request.v == 1
            && request.limit > 0
            && request.topics.iter().all(|t| *t != SyncTopic::Unknown),
    )?;
    let client = Client::connect(host)?;
    let mut cursor: Cursor = request
        .cursor
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|_| Failure::InvalidLink)?
        .unwrap_or_default();
    let mut library_next = None;
    let state = match request.scope {
        PullScope::Entry => {
            let entry = request.entry.as_ref().ok_or(Failure::InvalidLink)?;
            api19::require(
                cursor
                    .entry_key
                    .as_ref()
                    .is_none_or(|key| key == &entry.key),
            )?;
            Some(api19::manga(&client, entry)?)
        }
        PullScope::Library => {
            if let Some(key) = &cursor.entry_key {
                Some(api19::manga(
                    &client,
                    &EntryRef {
                        kind: MediaKindWire::Manga,
                        key: key.clone(),
                    },
                )?)
            } else {
                let data = api19::query(
                    &client,
                    api19::LIBRARY_STATE,
                    json!({"first":1,"after":cursor.after}),
                )?;
                let mut connection: Connection<MangaState> = api19::field(data, "mangas")?;
                if connection.page_info.has_next_page {
                    library_next =
                        Some(connection.page_info.end_cursor.ok_or(Failure::Unreadable)?);
                    api19::require(library_next != cursor.after)?;
                }
                api19::require(
                    connection.nodes.len() <= 1
                        && (!connection.nodes.is_empty() || !connection.page_info.has_next_page),
                )?;
                connection.nodes.pop()
            }
        }
        _ => return Err(Failure::InvalidLink),
    };
    let mut entries = Vec::new();
    let mut next_cursor = None;
    if let Some(state) = state {
        api19::complete(&state.categories)?;
        let entry = api19::entry(&state);
        let include_chapters = request.topics.iter().any(|t| {
            matches!(
                t,
                SyncTopic::ReadState | SyncTopic::PageProgress | SyncTopic::Bookmarks
            )
        });
        let mut chapters = Vec::new();
        let mut chapters_complete = false;
        if include_chapters {
            let data = api19::query(
                &client,
                api19::CHAPTER_STATES,
                json!({"id":state.id,"first":CHAPTER_CHUNK,"after":cursor.chapter_after}),
            )?;
            let connection: Connection<ChapterState> = api19::field(data, "chapters")?;
            let mut ids = BTreeSet::new();
            for chapter in connection.nodes {
                api19::require(chapter.manga_id == state.id && ids.insert(chapter.id))?;
                chapters.push(remote_chapter(chapter, &request.topics)?);
            }
            chapters_complete = cursor.chapter_after.is_none()
                && !connection.page_info.has_next_page
                && chapters.len() == connection.total_count;
            if connection.page_info.has_next_page {
                let after = connection.page_info.end_cursor.ok_or(Failure::Unreadable)?;
                api19::require(
                    Some(&after) != cursor.chapter_after.as_ref() && !chapters.is_empty(),
                )?;
                cursor.chapter_after = Some(after);
                if cursor.entry_key.is_none() {
                    cursor.after = library_next.clone();
                }
                cursor.entry_key = Some(entry.key.clone());
                next_cursor =
                    Some(serde_json::to_string(&cursor).map_err(|_| Failure::Unreadable)?);
            }
        }
        if next_cursor.is_none() && request.scope == PullScope::Library {
            let after = if cursor.entry_key.is_some() {
                cursor.after.take()
            } else {
                library_next
            };
            if let Some(after) = after {
                next_cursor = Some(
                    serde_json::to_string(&Cursor {
                        after: Some(after),
                        ..Cursor::default()
                    })
                    .map_err(|_| Failure::Unreadable)?,
                );
            }
        }
        entries.push(RemoteEntryState {
            entry,
            stub: Some(RemoteEntryStub {
                title: state.title,
                cover: None,
                status: match state.status.as_str() {
                    "ONGOING" => RemoteStatus::Ongoing,
                    "COMPLETED" => RemoteStatus::Completed,
                    "HIATUS" => RemoteStatus::Hiatus,
                    "CANCELLED" => RemoteStatus::Cancelled,
                    _ => RemoteStatus::Unknown,
                },
            }),
            in_library: request
                .topics
                .contains(&SyncTopic::Library)
                .then_some(state.in_library),
            library_added_at_ms: if request.topics.contains(&SyncTopic::Library) {
                api19::milliseconds(&state.in_library_at)?
            } else {
                None
            },
            category_ids: request.topics.contains(&SyncTopic::Categories).then(|| {
                state
                    .categories
                    .nodes
                    .into_iter()
                    .filter(|c| c.id != 0)
                    .map(|c| c.id.to_string())
                    .collect()
            }),
            chapters,
            chapters_complete,
        });
    }
    let categories = if request.topics.contains(&SyncTopic::Categories) {
        Some(categories(&client)?)
    } else {
        None
    };
    Ok(SyncPullResponse {
        v: 1,
        entries,
        next_cursor,
        watermark: None,
        categories,
    })
}
fn remote_chapter(state: ChapterState, topics: &[SyncTopic]) -> Result<RemoteChapterState> {
    let progress = topics.contains(&SyncTopic::PageProgress);
    Ok(RemoteChapterState {
        key: state.id.to_string(),
        number: state.chapter_number,
        read: topics
            .contains(&SyncTopic::ReadState)
            .then_some(state.is_read),
        read_at_ms: if topics.contains(&SyncTopic::ReadState) {
            api19::milliseconds(&state.last_read_at)?
        } else {
            None
        },
        last_page: if progress && state.page_count > 0 {
            u32::try_from(state.last_page_read).ok()
        } else {
            None
        },
        page_count: if progress {
            u32::try_from(state.page_count).ok()
        } else {
            None
        },
        bookmarked: topics
            .contains(&SyncTopic::Bookmarks)
            .then_some(state.is_bookmarked),
    })
}
