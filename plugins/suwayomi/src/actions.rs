//! Explicit state-changing operations; discovery and settings diagnostics remain nonmutating.

use std::collections::{BTreeMap, BTreeSet};

use ito_rs::actions::{
    ActionDescriptor, ActionEffect, ActionInput, ActionOutcome, ActionRequest, ActionResult,
    ActionRisk, ActionTarget, Confirmation, InputValue,
};
use ito_rs::sync::{EntryRef, EventOutcome, MediaKindWire};
use serde_json::{Value, json};

use crate::api19::{self, Connection};
use crate::backups;
use crate::error::{Failure, Result};
use crate::gql::Client;
use crate::host::Host;
use crate::{preferences, sync, trackers};

pub const DOWNLOADS: &str = "query PlatformDownloads{downloadStatus{state queue{position progress state tries chapter{id name isDownloaded mangaId} manga{id sourceId url title}}}}";
pub const UPDATE_STATUS: &str = "query PlatformUpdateStatus{lastUpdateTimestamp{timestamp} libraryUpdateStatus{jobsInfo{isRunning totalJobs finishedJobs skippedMangasCount skippedCategoriesCount} mangaUpdates{status manga{id title}}}}";
pub const EXTENSIONS: &str = "query PlatformExtensions($first:Int!,$offset:Int!,$query:String!){extensions(first:$first,offset:$offset,filter:{name:{includesInsensitive:$query}},order:[{by:NAME}]){totalCount nodes{pkgName name lang versionName isInstalled hasUpdate isObsolete contentWarning}}}";
pub const STORES: &str = "query PlatformStores{extensionStores{totalCount pageInfo{hasNextPage endCursor} nodes{name indexUrl}}}";

pub fn descriptor(id: &str, title: &str) -> ActionDescriptor {
    ActionDescriptor {
        id: id.into(),
        title: title.into(),
        subtitle: None,
        icon: None,
        risk: ActionRisk::StateChanging,
        confirm: None,
        inputs: Vec::new(),
        enabled: true,
        disabled_reason: None,
    }
}

pub fn done() -> ActionResult {
    ActionResult {
        v: 1,
        outcome: ActionOutcome::Done,
        message: None,
        effects: Vec::new(),
    }
}
pub fn no_change() -> ActionResult {
    ActionResult {
        outcome: ActionOutcome::NoChange,
        ..done()
    }
}
fn started() -> ActionResult {
    ActionResult {
        outcome: ActionOutcome::Started,
        message: Some(
            "The server accepted the job. Refresh its status to check completion.".into(),
        ),
        ..done()
    }
}

fn destructive(id: &str, title: &str, message: &str) -> ActionDescriptor {
    let mut action = descriptor(id, title);
    action.risk = ActionRisk::Destructive;
    action.confirm = Some(Confirmation {
        title: format!("{title}?"),
        message: message.into(),
        confirm_label: title.into(),
    });
    action
}

pub fn entry_from_params(params: &BTreeMap<String, String>) -> Result<EntryRef> {
    let key = params.get("manga").ok_or(Failure::InvalidLink)?;
    crate::keys::MediaKey::parse(key)?;
    Ok(EntryRef {
        kind: MediaKindWire::Manga,
        key: key.clone(),
    })
}

pub fn secret_input<'a>(request: &'a ActionRequest, id: &str) -> Result<&'a str> {
    match request.inputs.get(id) {
        Some(InputValue::Secret { value }) if !value.expose_secret().is_empty() => {
            Ok(value.expose_secret())
        }
        _ => Err(Failure::InvalidLink),
    }
}

fn text_input<'a>(request: &'a ActionRequest, id: &str) -> Result<&'a str> {
    match request.inputs.get(id) {
        Some(InputValue::Text { value }) => Ok(value),
        Some(InputValue::Choice { value }) => Ok(value),
        _ => Err(Failure::InvalidLink),
    }
}

pub fn list<H: Host>(host: &H, target: &ActionTarget) -> Result<Vec<ActionDescriptor>> {
    let client = Client::connect(host)?;
    match target {
        ActionTarget::Entry { entry }
        | ActionTarget::Chapter { entry, .. }
        | ActionTarget::Chapters { entry, .. } => {
            let state = api19::manga(&client, entry)?;
            let mut result = vec![
                descriptor("download.enqueue", "Download on server"),
                descriptor("download.dequeue", "Remove from server download queue"),
                destructive(
                    "download.delete",
                    "Delete server downloads",
                    "This removes server-downloaded chapter files, not Ito downloads or the source's files.",
                ),
            ];
            if matches!(target, ActionTarget::Entry { .. }) {
                result.push(descriptor("entry.refresh", "Refresh from source"));
                let mut category = descriptor("category.move", "Change server categories");
                category.inputs.push(ActionInput::MultiSelect {
                    id: "categories".into(),
                    title: "Server categories".into(),
                    options: sync::categories(&client)?
                        .into_iter()
                        .map(|c| ito_rs::actions::ChoiceOption {
                            value: c.id,
                            label: c.name,
                        })
                        .collect(),
                    default: state
                        .categories
                        .nodes
                        .into_iter()
                        .filter(|c| c.id != 0)
                        .map(|c| c.id.to_string())
                        .collect(),
                });
                result.push(category);
                let data = api19::query(&client, trackers::TRACKERS, json!({}))?;
                let connection: Connection<Value> = api19::field(data, "trackers")?;
                api19::complete(&connection)?;
                let mut search = descriptor("tracker.search", "Search server trackers");
                search.inputs = vec![
                    ActionInput::Choice {
                        id: "tracker".into(),
                        title: "Tracker".into(),
                        options: connection
                            .nodes
                            .iter()
                            .map(|t| {
                                Ok(ito_rs::actions::ChoiceOption {
                                    value: api19::int(t, "id")?.to_string(),
                                    label: api19::text(t, "name")?.into(),
                                })
                            })
                            .collect::<Result<_>>()?,
                        default: None,
                    },
                    ActionInput::Text {
                        id: "query".into(),
                        title: "Search query".into(),
                        placeholder: None,
                    },
                ];
                result.push(search);
                result.push(descriptor("tracker.records", "Manage server tracker links"));
            }
            Ok(result)
        }
        ActionTarget::Page { page_id, .. } => page_actions(page_id),
        ActionTarget::Row {
            page_id,
            row_id,
            params,
        } => row_actions(&client, page_id, row_id, params),
        ActionTarget::Source => Ok(vec![
            descriptor("backup.export", "Export server backup"),
            descriptor("backup.validate", "Validate server backup"),
            descriptor("backup.restore", "Restore server backup"),
        ]),
        _ => Err(Failure::InvalidLink),
    }
}

pub fn page_actions(page: &str) -> Result<Vec<ActionDescriptor>> {
    Ok(match page {
        "downloads" => vec![
            descriptor("download.start", "Start server downloader"),
            descriptor("download.stop", "Stop server downloader"),
            destructive(
                "download.clear",
                "Clear server download queue",
                "Queued downloads will be removed. Existing downloaded files are kept.",
            ),
        ],
        "updates" => vec![
            descriptor("update.start", "Update server library"),
            descriptor("update.stop", "Stop library update"),
        ],
        "extensions" => vec![descriptor("extension.refresh", "Refresh extension catalog")],
        "stores" => {
            let mut add = destructive(
                "store.add",
                "Add extension store",
                "Trust only a store you chose. Installing extensions runs third-party code on your server.",
            );
            add.inputs = vec![ActionInput::Text {
                id: "url".into(),
                title: "HTTPS store index URL".into(),
                placeholder: None,
            }];
            vec![
                add,
                descriptor("extension.refresh", "Refresh extension catalog"),
            ]
        }
        "backups" => vec![
            descriptor("backup.export", "Export server backup"),
            descriptor("backup.validate", "Validate server backup"),
            descriptor("backup.restore", "Restore server backup"),
        ],
        "restore" | "sources" | "preferences" | "trackers" | "tracker" | "tracker_search"
        | "tracker_records" => Vec::new(),
        _ => return Err(Failure::InvalidLink),
    })
}

pub fn row_actions<H: Host>(
    client: &Client<'_, H>,
    page: &str,
    row: &str,
    params: &BTreeMap<String, String>,
) -> Result<Vec<ActionDescriptor>> {
    Ok(match page {
        "backups" => match row {
            "export" => vec![descriptor("backup.export", "Create and share export")],
            "validate" => vec![descriptor("backup.validate", "Choose and validate file")],
            "restore" => vec![descriptor(
                "backup.restore",
                "Choose, validate and confirm restore",
            )],
            _ => return Err(Failure::InvalidLink),
        },
        "downloads" => {
            let mut reorder = descriptor("download.reorder", "Move in download queue");
            reorder.inputs = vec![ActionInput::Number {
                id: "position".into(),
                title: "Position (zero-based)".into(),
                min: Some(0.0),
                max: None,
                step: Some(1.0),
                default: None,
            }];
            vec![
                descriptor("download.dequeue", "Remove from download queue"),
                reorder,
            ]
        }
        "extensions" => vec![
            destructive(
                "extension.install",
                "Install extension",
                "This installs and runs third-party code inside your server. Continue only if you trust the extension and its store.",
            ),
            destructive(
                "extension.update",
                "Update extension",
                "This replaces third-party code inside your server. Continue only if you trust its store.",
            ),
            destructive(
                "extension.uninstall",
                "Uninstall extension",
                "Sources from this extension will become unavailable until it is reinstalled.",
            ),
        ],
        "stores" => vec![destructive(
            "store.remove",
            "Remove extension store",
            "This removes the extension catalog from the server. Installed extensions are not uninstalled.",
        )],
        "preferences" => vec![preferences::descriptor(
            client,
            params.get("source").ok_or(Failure::InvalidLink)?,
            row,
        )?],
        "trackers" | "tracker" => trackers::auth_actions(api19::decimal(
            params.get("tracker").map_or(row, String::as_str),
        )?),
        "tracker_search" => vec![trackers::bind_descriptor(
            client,
            api19::decimal(params.get("tracker").ok_or(Failure::InvalidLink)?)?,
        )?],
        "tracker_records" => {
            let entry = entry_from_params(params)?;
            let records = trackers::records(client, &entry)?;
            let id = api19::decimal(row)?;
            let record = records
                .iter()
                .find(|r| r["id"].as_i64() == Some(i64::from(id)))
                .ok_or(Failure::InvalidLink)?;
            trackers::record_actions(client, record)?
        }
        _ => return Err(Failure::InvalidLink),
    })
}

/// Publishes refresh effects only after the selected operation has acknowledged its result.
pub fn run<H: Host>(host: &H, request: ActionRequest) -> Result<ActionResult> {
    let page = match &request.target {
        ActionTarget::Page { page_id, .. } | ActionTarget::Row { page_id, .. } => {
            Some(page_id.clone())
        }
        _ => None,
    };
    let entry = matches!(
        &request.target,
        ActionTarget::Entry { .. } | ActionTarget::Chapter { .. } | ActionTarget::Chapters { .. }
    );
    let mut result = execute(host, request)?;
    if result.effects.is_empty()
        && matches!(
            result.outcome,
            ActionOutcome::Done
                | ActionOutcome::NoChange
                | ActionOutcome::Started
                | ActionOutcome::Partial { .. }
        )
    {
        if let Some(page_id) = page {
            result.effects.push(ActionEffect::ReloadPage { page_id });
        } else if entry {
            result
                .effects
                .extend([ActionEffect::ReloadEntry, ActionEffect::ReloadChapters]);
        }
    }
    Ok(result)
}

fn execute<H: Host>(host: &H, request: ActionRequest) -> Result<ActionResult> {
    api19::require(request.v == 1 && request.inputs.len() <= 8)?;
    let client = Client::connect(host)?;
    let (page, row, params) = match &request.target {
        ActionTarget::Page { page_id, params } => (Some(page_id.as_str()), None, params.clone()),
        ActionTarget::Row {
            page_id,
            row_id,
            params,
        } => (
            Some(page_id.as_str()),
            Some(row_id.as_str()),
            params.clone(),
        ),
        ActionTarget::Entry { entry }
        | ActionTarget::Chapter { entry, .. }
        | ActionTarget::Chapters { entry, .. } => (
            None,
            None,
            BTreeMap::from([("manga".into(), entry.key.clone())]),
        ),
        ActionTarget::Source => (None, None, BTreeMap::new()),
        _ => return Err(Failure::InvalidLink),
    };
    if request.action_id.starts_with("backup.") {
        api19::require(matches!(&request.target, ActionTarget::Source) || page == Some("backups"))?;
        return backups::run(&client, &request);
    }
    api19::require(request.continuation.is_none())?;
    if request.action_id == "preference.edit" {
        api19::require(page == Some("preferences"))?;
        return preferences::run(
            &client,
            &request,
            params.get("source").ok_or(Failure::InvalidLink)?,
            row.ok_or(Failure::InvalidLink)?,
        );
    }
    if request.action_id == "tracker.search" || request.action_id == "tracker.records" {
        api19::require(matches!(request.target, ActionTarget::Entry { .. }))?;
        let entry = entry_from_params(&params)?;
        api19::manga(&client, &entry)?;
        let mut params = params;
        let page_id = if request.action_id == "tracker.search" {
            api19::require(request.inputs.len() == 2)?;
            params.insert(
                "tracker".into(),
                api19::decimal(text_input(&request, "tracker")?)?.to_string(),
            );
            params.insert("query".into(), text_input(&request, "query")?.to_owned());
            "tracker_search"
        } else {
            api19::require(request.inputs.is_empty())?;
            "tracker_records"
        };
        return Ok(ActionResult {
            effects: vec![ActionEffect::OpenPage {
                page_id: page_id.into(),
                params,
            }],
            ..done()
        });
    }
    if request.action_id.starts_with("tracker.") {
        api19::require(matches!(
            page,
            Some("trackers" | "tracker" | "tracker_search" | "tracker_records")
        ))?;
        return trackers::run(&client, &request, &params, row);
    }
    match request.action_id.as_str() {
        "download.enqueue" | "download.dequeue" | "download.delete" => {
            download(&client, &request, page, row, &params)
        }
        "download.start" | "download.stop" | "download.clear" | "download.reorder" => {
            download_control(&client, &request, page, row)
        }
        "entry.refresh" => {
            api19::require(
                matches!(request.target, ActionTarget::Entry { .. }) && request.inputs.is_empty(),
            )?;
            let state = api19::manga(&client, &entry_from_params(&params)?)?;
            let data = api19::mutate(
                &client,
                "mutation PlatformRefresh($input:FetchMangaAndChaptersInput!){fetchMangaAndChapters(input:$input){manga{id initialized}}}",
                json!({"id":state.id,"fetchManga":true,"fetchChapters":true}),
            )?;
            api19::require(
                data["fetchMangaAndChapters"]["manga"]["id"].as_i64() == Some(i64::from(state.id)),
            )?;
            Ok(ActionResult {
                effects: vec![ActionEffect::ReloadEntry, ActionEffect::ReloadChapters],
                ..done()
            })
        }
        "category.move" => {
            api19::require(
                matches!(request.target, ActionTarget::Entry { .. }) && request.inputs.len() <= 1,
            )?;
            let state = api19::manga(&client, &entry_from_params(&params)?)?;
            let Some(InputValue::MultiSelect { values }) = request.inputs.get("categories") else {
                return if request.inputs.is_empty() {
                    Ok(no_change())
                } else {
                    Err(Failure::InvalidLink)
                };
            };
            let desired = values
                .iter()
                .map(|v| api19::decimal(v))
                .collect::<Result<BTreeSet<_>>>()?;
            api19::require(desired.len() == values.len())?;
            let managed = sync::categories(&client)?
                .iter()
                .map(|c| api19::decimal(&c.id))
                .collect::<Result<_>>()?;
            let outcome = sync::change_categories(&client, &state, &desired, Some(&managed))?;
            Ok(if outcome == EventOutcome::AlreadyApplied {
                no_change()
            } else {
                done()
            })
        }
        "update.start" | "update.stop" => {
            api19::require(page == Some("updates") && row.is_none() && request.inputs.is_empty())?;
            let status = api19::query(&client, UPDATE_STATUS, json!({}))?;
            let running = api19::boolean(
                api19::object(&status["libraryUpdateStatus"], "jobsInfo")?,
                "isRunning",
            )?;
            if request.action_id == "update.start" {
                if running {
                    return Ok(no_change());
                }
                let value = api19::mutate(
                    &client,
                    "mutation PlatformUpdateLibrary($input:UpdateLibraryInput!){updateLibrary(input:$input){updateStatus{jobsInfo{isRunning totalJobs finishedJobs}}}}",
                    json!({}),
                )?;
                api19::object(
                    api19::object(api19::object(&value, "updateLibrary")?, "updateStatus")?,
                    "jobsInfo",
                )?;
                Ok(started())
            } else {
                if !running {
                    return Ok(no_change());
                }
                let value = api19::mutate(
                    &client,
                    "mutation PlatformStopUpdate($input:UpdateStopInput!){updateStop(input:$input){clientMutationId}}",
                    json!({"clientMutationId":request.invocation_id}),
                )?;
                api19::object(&value, "updateStop")?;
                // Stop requests are not proof of job completion.
                Ok(started())
            }
        }
        "extension.install"
        | "extension.update"
        | "extension.uninstall"
        | "extension.refresh"
        | "store.add"
        | "store.remove" => extensions(&client, &request, page, row),
        _ => Err(Failure::InvalidLink),
    }
}

fn target_chapters<H: Host>(
    client: &Client<'_, H>,
    target: &ActionTarget,
) -> Result<Vec<api19::ChapterState>> {
    match target {
        ActionTarget::Chapter { entry, chapter } => {
            Ok(vec![api19::chapter(client, entry, &chapter.key)?])
        }
        ActionTarget::Chapters { entry, chapters } => {
            api19::require(!chapters.is_empty() && chapters.len() <= 200)?;
            chapters
                .iter()
                .map(|chapter| api19::chapter(client, entry, &chapter.key))
                .collect()
        }
        ActionTarget::Entry { entry } => {
            let manga = api19::manga(client, entry)?;
            let mut states = Vec::new();
            let mut after: Option<String> = None;
            let mut cursors = BTreeSet::new();
            let mut ids = BTreeSet::new();
            loop {
                let data = api19::query(
                    client,
                    api19::CHAPTER_STATES,
                    json!({"id":manga.id,"first":2000,"after":after}),
                )?;
                let chapters: Connection<api19::ChapterState> = api19::field(data, "chapters")?;
                api19::require(!chapters.page_info.has_next_page || !chapters.nodes.is_empty())?;
                for state in chapters.nodes {
                    api19::require(state.manga_id == manga.id && ids.insert(state.id))?;
                    states.push(state);
                }
                api19::require(states.len() <= ito_rs::catalog::MAX_CHAPTERS)?;
                if !chapters.page_info.has_next_page {
                    api19::require(states.len() == chapters.total_count)?;
                    break;
                }
                let cursor = chapters.page_info.end_cursor.ok_or(Failure::Unreadable)?;
                api19::require(cursors.insert(cursor.clone()))?;
                after = Some(cursor);
            }
            Ok(states)
        }
        _ => Err(Failure::InvalidLink),
    }
}

fn download<H: Host>(
    client: &Client<'_, H>,
    request: &ActionRequest,
    page: Option<&str>,
    row: Option<&str>,
    _params: &BTreeMap<String, String>,
) -> Result<ActionResult> {
    api19::require(request.inputs.is_empty())?;
    if request.action_id == "download.delete" {
        api19::require(request.confirmed)?;
    }
    let status = api19::query(client, DOWNLOADS, json!({}))?;
    let queue = api19::array(api19::object(&status, "downloadStatus")?, "queue")?;
    let chapters = if page == Some("downloads") {
        api19::require(request.action_id == "download.dequeue")?;
        let id = api19::decimal(row.ok_or(Failure::InvalidLink)?)?;
        let Some(item) = queue
            .iter()
            .find(|q| q["chapter"]["id"].as_i64() == Some(i64::from(id)))
        else {
            return Ok(no_change());
        };
        let manga = api19::object(item, "manga")?;
        let key = crate::keys::media_key(
            crate::keys::MangaId::new(api19::int(manga, "id")?),
            api19::text(manga, "sourceId")?,
            api19::text(manga, "url")?,
        );
        let entry = EntryRef {
            kind: MediaKindWire::Manga,
            key,
        };
        vec![api19::chapter(client, &entry, &id.to_string())?]
    } else {
        target_chapters(client, &request.target)?
    };
    let queued_ids: BTreeSet<_> = queue
        .iter()
        .map(|item| api19::int(&item["chapter"], "id"))
        .collect::<Result<_>>()?;
    let mut ids = Vec::new();
    let mut unique = BTreeSet::new();
    for state in chapters {
        api19::require(unique.insert(state.id))?;
        let queued = queued_ids.contains(&state.id);
        let needed = match request.action_id.as_str() {
            "download.enqueue" => !queued && !state.is_downloaded,
            "download.dequeue" => queued,
            // An incomplete download can leave server files while isDownloaded is false.
            // Explicit deletion therefore needs the cleanup operation's acknowledgment.
            _ => true,
        };
        if needed {
            ids.push(state.id);
        }
    }
    if ids.is_empty() {
        return Ok(no_change());
    }
    let (document, field) = match request.action_id.as_str() {
        "download.enqueue" => (
            "mutation PlatformEnqueue($input:EnqueueChapterDownloadsInput!){enqueueChapterDownloads(input:$input){downloadStatus{state queue{chapter{id}}}}}",
            "enqueueChapterDownloads",
        ),
        "download.dequeue" => (
            "mutation PlatformDequeue($input:DequeueChapterDownloadsInput!){dequeueChapterDownloads(input:$input){downloadStatus{state queue{chapter{id}}}}}",
            "dequeueChapterDownloads",
        ),
        _ => (
            "mutation PlatformDeleteDownloads($input:DeleteDownloadedChaptersInput!){deleteDownloadedChapters(input:$input){chapters{id isDownloaded}}}",
            "deleteDownloadedChapters",
        ),
    };
    let data = api19::mutate(client, document, json!({"ids":ids}))?;
    let payload = api19::object(&data, field)?;
    if request.action_id == "download.delete" {
        let chapters = api19::array(payload, "chapters")?;
        let mut acknowledged = BTreeSet::new();
        for chapter in chapters {
            api19::require(
                !api19::boolean(chapter, "isDownloaded")?
                    && acknowledged.insert(api19::int(chapter, "id")?),
            )?;
        }
        api19::require(
            acknowledged.len() == ids.len() && ids.iter().all(|id| acknowledged.contains(id)),
        )?;
        Ok(done())
    } else {
        let queue = api19::array(api19::object(payload, "downloadStatus")?, "queue")?;
        let queued_ids: BTreeSet<_> = queue
            .iter()
            .map(|item| api19::int(&item["chapter"], "id"))
            .collect::<Result<_>>()?;
        for id in ids {
            api19::require(queued_ids.contains(&id) == (request.action_id == "download.enqueue"))?;
        }
        Ok(if request.action_id == "download.enqueue" {
            started()
        } else {
            done()
        })
    }
}

fn download_control<H: Host>(
    client: &Client<'_, H>,
    request: &ActionRequest,
    page: Option<&str>,
    row: Option<&str>,
) -> Result<ActionResult> {
    api19::require(page == Some("downloads"))?;
    let value = api19::query(client, DOWNLOADS, json!({}))?;
    let status = api19::object(&value, "downloadStatus")?;
    let queue = api19::array(status, "queue")?;
    let mut input = json!({});
    let (doc, field, expected) = match request.action_id.as_str() {
        "download.start" => {
            api19::require(row.is_none() && request.inputs.is_empty())?;
            if api19::text(status, "state")? == "STARTED" {
                return Ok(no_change());
            }
            (
                "mutation PlatformStart($input:StartDownloaderInput!){startDownloader(input:$input){downloadStatus{state}}}",
                "startDownloader",
                Some("STARTED"),
            )
        }
        "download.stop" => {
            api19::require(row.is_none() && request.inputs.is_empty())?;
            if api19::text(status, "state")? == "STOPPED" {
                return Ok(no_change());
            }
            (
                "mutation PlatformStop($input:StopDownloaderInput!){stopDownloader(input:$input){downloadStatus{state}}}",
                "stopDownloader",
                Some("STOPPED"),
            )
        }
        "download.clear" => {
            api19::require(row.is_none() && request.inputs.is_empty() && request.confirmed)?;
            if queue.is_empty() {
                return Ok(no_change());
            }
            (
                "mutation PlatformClear($input:ClearDownloaderInput!){clearDownloader(input:$input){downloadStatus{state queue{position}}}}",
                "clearDownloader",
                None,
            )
        }
        "download.reorder" => {
            api19::require(request.inputs.len() == 1)?;
            let id = api19::decimal(row.ok_or(Failure::InvalidLink)?)?;
            let item = queue
                .iter()
                .find(|q| q["chapter"]["id"].as_i64() == Some(i64::from(id)))
                .ok_or(Failure::InvalidLink)?;
            let Some(InputValue::Number { value }) = request.inputs.get("position") else {
                return Err(Failure::InvalidLink);
            };
            api19::require(
                value.is_finite()
                    && value.fract() == 0.0
                    && *value >= 0.0
                    && *value < (queue.len() as f64),
            )?;
            let to = value
                .to_string()
                .parse::<i32>()
                .map_err(|_| Failure::InvalidLink)?;
            if api19::int(item, "position")? == to {
                return Ok(no_change());
            }
            // Derive the owner from the queue snapshot, then verify its signed identity.
            let manga = api19::object(item, "manga")?;
            let entry = EntryRef {
                kind: MediaKindWire::Manga,
                key: crate::keys::media_key(
                    crate::keys::MangaId::new(api19::int(manga, "id")?),
                    api19::text(manga, "sourceId")?,
                    api19::text(manga, "url")?,
                ),
            };
            api19::chapter(client, &entry, &id.to_string())?;
            input = json!({"chapterId":id,"to":to});
            (
                "mutation PlatformReorder($input:ReorderChapterDownloadInput!){reorderChapterDownload(input:$input){downloadStatus{state queue{position chapter{id}}}}}",
                "reorderChapterDownload",
                None,
            )
        }
        _ => return Err(Failure::InvalidLink),
    };
    let data = api19::mutate(client, doc, input.clone())?;
    let after = api19::object(api19::object(&data, field)?, "downloadStatus")?;
    if let Some(expected) = expected {
        api19::require(api19::text(after, "state")? == expected)?;
    }
    if request.action_id == "download.clear" {
        api19::require(api19::array(after, "queue")?.is_empty())?;
    }
    if request.action_id == "download.reorder" {
        api19::require(
            api19::array(after, "queue")?
                .iter()
                .any(|q| q["chapter"]["id"] == input["chapterId"] && q["position"] == input["to"]),
        )?;
    }
    Ok(if request.action_id == "download.start" {
        started()
    } else {
        done()
    })
}

fn extensions<H: Host>(
    client: &Client<'_, H>,
    request: &ActionRequest,
    page: Option<&str>,
    row: Option<&str>,
) -> Result<ActionResult> {
    match request.action_id.as_str() {
        "extension.refresh" => {
            api19::require(
                matches!(page, Some("extensions" | "stores"))
                    && row.is_none()
                    && request.inputs.is_empty(),
            )?;
            let value = api19::mutate(
                client,
                "mutation PlatformExtensionCatalog($input:FetchExtensionsInput!){fetchExtensions(input:$input){extensions{pkgName} extensionStores{indexUrl}}}",
                json!({}),
            )?;
            let payload = api19::object(&value, "fetchExtensions")?;
            api19::array(payload, "extensions")?;
            api19::array(payload, "extensionStores")?;
            Ok(done())
        }
        "store.add" | "store.remove" => {
            api19::require(page == Some("stores") && request.confirmed)?;
            let data = api19::query(client, STORES, json!({}))?;
            let stores: Connection<Value> = api19::field(data, "extensionStores")?;
            api19::complete(&stores)?;
            let url = if request.action_id == "store.add" {
                api19::require(row.is_none() && request.inputs.len() == 1)?;
                text_input(request, "url")?.to_owned()
            } else {
                api19::require(request.inputs.is_empty())?;
                let row = row.ok_or(Failure::InvalidLink)?;
                let store = stores
                    .nodes
                    .iter()
                    .find(|s| {
                        s["indexUrl"]
                            .as_str()
                            .is_some_and(|url| crate::keys::identity_digest(&[url]) == row)
                    })
                    .ok_or(Failure::InvalidLink)?;
                api19::text(store, "indexUrl")?.to_owned()
            };
            safe_store_url(&url)?;
            let add = request.action_id == "store.add";
            if add
                && stores
                    .nodes
                    .iter()
                    .any(|s| s["indexUrl"].as_str() == Some(&url))
            {
                return Ok(no_change());
            }
            let (doc, field) = if add {
                (
                    "mutation PlatformAddStore($input:AddExtensionStoreInput!){addExtensionStore(input:$input){extensionStore{indexUrl}}}",
                    "addExtensionStore",
                )
            } else {
                (
                    "mutation PlatformRemoveStore($input:RemoveExtensionStoreInput!){removeExtensionStore(input:$input){extensionStore{indexUrl}}}",
                    "removeExtensionStore",
                )
            };
            let value = api19::mutate(client, doc, json!({"indexUrl":url}))?;
            api19::require(value[field]["extensionStore"]["indexUrl"].as_str() == Some(&url))?;
            let after = api19::query(client, STORES, json!({}))?;
            let after: Connection<Value> = api19::field(after, "extensionStores")?;
            api19::complete(&after)?;
            api19::require(
                after
                    .nodes
                    .iter()
                    .any(|s| s["indexUrl"].as_str() == Some(&url))
                    == add,
            )?;
            Ok(done())
        }
        "extension.install" | "extension.update" | "extension.uninstall" => {
            api19::require(
                page == Some("extensions") && request.confirmed && request.inputs.is_empty(),
            )?;
            let pkg = row.ok_or(Failure::InvalidLink)?;
            let data = api19::query(
                client,
                "query PlatformExtension($id:String!){extension(pkgName:$id){pkgName isInstalled hasUpdate}}",
                json!({"id":pkg}),
            )?;
            let current = api19::object(&data, "extension")?;
            api19::require(api19::text(current, "pkgName")? == pkg)?;
            let installed = api19::boolean(current, "isInstalled")?;
            let field = match request.action_id.as_str() {
                "extension.install" => {
                    if installed {
                        return Ok(no_change());
                    }
                    "install"
                }
                "extension.update" => {
                    api19::require(installed)?;
                    if !api19::boolean(current, "hasUpdate")? {
                        return Ok(no_change());
                    }
                    "update"
                }
                _ => {
                    if !installed {
                        return Ok(no_change());
                    }
                    "uninstall"
                }
            };
            let mut patch = json!({});
            patch[field] = json!(true);
            let value = api19::mutate(
                client,
                "mutation PlatformExtensionChange($input:UpdateExtensionInput!){updateExtension(input:$input){extension{pkgName isInstalled hasUpdate}}}",
                json!({"id":pkg,"patch":patch}),
            )?;
            let after = api19::object(api19::object(&value, "updateExtension")?, "extension")?;
            api19::require(
                api19::text(after, "pkgName")? == pkg
                    && api19::boolean(after, "isInstalled")? == (field != "uninstall")
                    && (field != "update" || !api19::boolean(after, "hasUpdate")?),
            )?;
            Ok(done())
        }
        _ => Err(Failure::InvalidLink),
    }
}

fn safe_store_url(url: &str) -> Result<()> {
    let rest = url.strip_prefix("https://").ok_or(Failure::InvalidLink)?;
    let authority = rest.split('/').next().ok_or(Failure::InvalidLink)?;
    api19::require(
        !authority.is_empty()
            && !authority.contains('@')
            && !url.contains(['?', '#', '\\'])
            && !url.chars().any(|c| c.is_control() || c.is_whitespace()),
    )
}
