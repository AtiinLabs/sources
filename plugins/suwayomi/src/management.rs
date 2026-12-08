//! Bounded server management pages with explicit navigation and nonmutating refresh.

use std::collections::BTreeMap;

use ito_rs::actions::{ActionDescriptor, SystemIcon};
use ito_rs::pages::{
    Accessory, EmptyState, Layout, ManagementEntry, ManagementIndex, ManagementPage, Navigation,
    PageRequest, Progress, RefreshPolicy, Row, RowStatus, SearchSpec, Section,
};
use serde_json::{Value, json};

use crate::actions;
use crate::api19::{self, Connection};
use crate::error::{Failure, Result};
use crate::gql::Client;
use crate::host::Host;
use crate::{preferences, trackers};

const ENTRIES: [(&str, &str, SystemIcon); 7] = [
    ("downloads", "Server downloads", SystemIcon::Download),
    ("updates", "Library update", SystemIcon::Refresh),
    ("extensions", "Extensions", SystemIcon::Gear),
    ("stores", "Extension stores", SystemIcon::Link),
    ("sources", "Source preferences", SystemIcon::Gear),
    ("backups", "Server backups", SystemIcon::Tray),
    ("trackers", "Server trackers", SystemIcon::Bookmark),
];

pub fn index() -> ManagementIndex {
    ManagementIndex {
        v: 1,
        entries: ENTRIES
            .into_iter()
            .map(|(id, title, icon)| ManagementEntry {
                id: id.into(),
                title: title.into(),
                subtitle: None,
                icon: Some(icon),
                badge: None,
            })
            .collect(),
    }
}

pub fn row(id: &str, title: &str) -> Row {
    Row {
        id: id.into(),
        title: title.into(),
        subtitle: None,
        detail: None,
        image: None,
        badges: Vec::new(),
        progress: None,
        status: RowStatus::Normal,
        accessory: Accessory::None,
        navigation: None,
        primary_action: None,
        actions: Vec::new(),
    }
}

fn navigate(row: &mut Row, page: &str, params: BTreeMap<String, String>) {
    row.navigation = Some(Navigation::Page {
        page_id: page.into(),
        params,
    });
    row.accessory = Accessory::Chevron;
}

fn page_shell(title: &str, rows: Vec<Row>, actions: Vec<ActionDescriptor>) -> ManagementPage {
    let empty = rows.is_empty().then(|| EmptyState {
        title: "No items".into(),
        message: Some("The server returned no items for this page.".into()),
        icon: None,
    });
    ManagementPage {
        v: 1,
        title: title.into(),
        subtitle: None,
        sections: vec![Section {
            id: "items".into(),
            title: None,
            footer: None,
            layout: Layout::List,
            rows,
            actions: Vec::new(),
        }],
        search: None,
        filters: Vec::new(),
        actions,
        refresh: RefreshPolicy::OnAppear,
        next_cursor: None,
        empty,
        footer: None,
    }
}

fn window<T>(mut items: Vec<T>, offset: usize, limit: usize) -> Result<(Vec<T>, Option<String>)> {
    api19::require(offset <= items.len())?;
    let end = offset.saturating_add(limit).min(items.len());
    let next = (end < items.len()).then(|| end.to_string());
    items.truncate(end);
    Ok((items.into_iter().skip(offset).collect(), next))
}

pub fn page<H: Host>(host: &H, request: &PageRequest) -> Result<ManagementPage> {
    api19::require(request.v == 1 && request.limit > 0 && request.limit <= 100)?;
    let client = Client::connect(host)?;
    let limit = usize::try_from(request.limit).map_err(|_| Failure::InvalidLink)?;
    let offset = request
        .cursor
        .as_deref()
        .map(str::parse::<usize>)
        .transpose()
        .map_err(|_| Failure::InvalidLink)?
        .unwrap_or(0);
    api19::require(offset <= i32::MAX as usize)?;
    let mut next = None;
    let mut footer = None;
    let mut polling = false;
    let (title, rows) = match request.page_id.as_str() {
        "downloads" => {
            let data = api19::query(&client, actions::DOWNLOADS, json!({}))?;
            let status = api19::object(&data, "downloadStatus")?;
            let queue = api19::array(status, "queue")?;
            footer = Some(format!(
                "Downloader: {}. These downloads are on the server, not in Ito.",
                api19::text(status, "state")?
            ));
            let mut rows = Vec::with_capacity(queue.len());
            for item in queue {
                let chapter = api19::object(item, "chapter")?;
                let mut row = row(
                    &api19::int(chapter, "id")?.to_string(),
                    api19::text(chapter, "name")?,
                );
                let manga = api19::object(item, "manga")?;
                row.subtitle = Some(api19::text(manga, "title")?.into());
                row.detail = Some(format!(
                    "{} · position {}",
                    api19::text(item, "state")?,
                    api19::int(item, "position")?
                ));
                let progress = item["progress"]
                    .as_f64()
                    .filter(|p| p.is_finite() && (0.0..=1.0).contains(p))
                    .ok_or(Failure::Unreadable)?;
                row.progress = Some(Progress {
                    value: Some(progress as f32),
                    label: None,
                });
                row.actions = actions::row_actions(&client, "downloads", &row.id, &request.params)?;
                rows.push(row);
            }
            let (rows, cursor) = window(rows, offset, limit)?;
            next = cursor;
            polling = true;
            ("Server downloads", rows)
        }
        "updates" => {
            let data = api19::query(&client, actions::UPDATE_STATUS, json!({}))?;
            let status = api19::object(&data, "libraryUpdateStatus")?;
            let info = api19::object(status, "jobsInfo")?;
            polling = api19::boolean(info, "isRunning")?;
            let mut summary = row(
                "summary",
                if polling {
                    "Library update running"
                } else {
                    "Library update idle"
                },
            );
            let total = api19::int(info, "totalJobs")?;
            let finished = api19::int(info, "finishedJobs")?;
            api19::require(total >= 0 && finished >= 0)?;
            summary.detail = Some(format!("{finished} of {total} jobs finished"));
            summary.progress = Some(Progress {
                value: if total > 0 {
                    Some((finished as f32 / total as f32).clamp(0.0, 1.0))
                } else {
                    None
                },
                label: None,
            });
            let mut rows = vec![summary];
            for job in api19::array(status, "mangaUpdates")? {
                let manga = api19::object(job, "manga")?;
                let mut row = row(
                    &format!("manga.{}", api19::int(manga, "id")?),
                    api19::text(manga, "title")?,
                );
                row.subtitle = Some(api19::text(job, "status")?.into());
                rows.push(row);
            }
            let (rows, cursor) = window(rows, offset, limit)?;
            next = cursor;
            footer=Some("An accepted job is not a completed update. Server eligibility rules may skip entries.".into());
            ("Library update", rows)
        }
        "extensions" => {
            let data = api19::query(
                &client,
                actions::EXTENSIONS,
                json!({"first":limit,"offset":offset,"query":request.query.as_deref().unwrap_or("")}),
            )?;
            let connection = api19::object(&data, "extensions")?;
            let nodes = api19::array(connection, "nodes")?;
            let total = connection["totalCount"]
                .as_u64()
                .ok_or(Failure::Unreadable)?;
            api19::require(
                nodes.len() <= limit
                    && (!nodes.is_empty() || u64::try_from(offset).is_ok_and(|n| n >= total)),
            )?;
            if u64::try_from(offset + nodes.len()).is_ok_and(|n| n < total) {
                next = Some((offset + nodes.len()).to_string());
            }
            let mut rows = Vec::new();
            for extension in nodes {
                let mut row = row(
                    api19::text(extension, "pkgName")?,
                    api19::text(extension, "name")?,
                );
                let installed = api19::boolean(extension, "isInstalled")?;
                row.subtitle = Some(format!(
                    "{} · {} · {}",
                    api19::text(extension, "lang")?,
                    api19::text(extension, "versionName")?,
                    if installed {
                        "Installed"
                    } else {
                        "Not installed"
                    }
                ));
                let descriptors =
                    actions::row_actions(&client, "extensions", &row.id, &request.params)?;
                row.actions = descriptors
                    .into_iter()
                    .filter(|a| match a.id.as_str() {
                        "extension.install" => !installed,
                        "extension.update" => {
                            installed && extension["hasUpdate"].as_bool() == Some(true)
                        }
                        _ => installed,
                    })
                    .collect();
                rows.push(row);
            }
            footer=Some("Installing or updating extensions runs third-party code on the server. Trust only extensions and stores you chose.".into());
            ("Extensions", rows)
        }
        "stores" => {
            let data = api19::query(&client, actions::STORES, json!({}))?;
            let connection: Connection<Value> = api19::field(data, "extensionStores")?;
            api19::complete(&connection)?;
            let mut rows = Vec::new();
            for store in connection.nodes {
                let url = api19::text(&store, "indexUrl")?;
                let mut row = row(
                    &crate::keys::identity_digest(&[url]),
                    api19::text(&store, "name")?,
                );
                // URLs can contain credentials; never echo store URLs into the page.
                row.actions = actions::row_actions(&client, "stores", &row.id, &request.params)?;
                rows.push(row);
            }
            let (rows, cursor) = window(rows, offset, limit)?;
            next = cursor;
            ("Extension stores", rows)
        }
        "sources" => {
            let data = api19::query(
                &client,
                "query PlatformSources($first:Int!,$offset:Int!){sources(first:$first,offset:$offset,order:[{by:NAME}]){totalCount nodes{id displayName isConfigurable}}}",
                json!({"first":limit,"offset":offset}),
            )?;
            let connection = api19::object(&data, "sources")?;
            let nodes = api19::array(connection, "nodes")?;
            let total = connection["totalCount"]
                .as_u64()
                .ok_or(Failure::Unreadable)?;
            api19::require(
                nodes.len() <= limit
                    && (!nodes.is_empty() || u64::try_from(offset).is_ok_and(|n| n >= total)),
            )?;
            if u64::try_from(offset + nodes.len()).is_ok_and(|n| n < total) {
                next = Some((offset + nodes.len()).to_string());
            }
            let mut rows = Vec::new();
            for source in nodes {
                let id = api19::text(source, "id")?;
                let mut row = row(id, api19::text(source, "displayName")?);
                if api19::boolean(source, "isConfigurable")? {
                    navigate(
                        &mut row,
                        "preferences",
                        BTreeMap::from([("source".into(), id.into())]),
                    );
                } else {
                    row.subtitle = Some("No server preferences available".into());
                }
                rows.push(row);
            }
            ("Source preferences", rows)
        }
        "preferences" => {
            let source = request.params.get("source").ok_or(Failure::InvalidLink)?;
            let prefs = preferences::read(&client, source)?;
            let rows = prefs
                .iter()
                .map(preferences::Preference::row)
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect();
            let (rows, cursor) = window(rows, offset, limit)?;
            next = cursor;
            footer=Some("Text values are hidden because extensions may use them for credentials. Only touched fields are submitted. Null is not a reset operation.".into());
            ("Source preferences", rows)
        }
        "backups" => {
            api19::require(offset == 0)?;
            let mut export = row("export", "Export a server backup");
            export.actions = vec![actions::descriptor(
                "backup.export",
                "Create and share export",
            )];
            let mut validate = row("validate", "Validate a server backup");
            validate.actions = vec![actions::descriptor(
                "backup.validate",
                "Choose and validate file",
            )];
            let mut restore = row("restore", "Restore a server backup");
            restore.actions = vec![actions::descriptor(
                "backup.restore",
                "Choose, validate and confirm restore",
            )];
            footer=Some("These are Suwayomi server backups, not Ito backups. Files move through the native picker and streaming transfer service. Restore requires a separate confirmation after validation.".into());
            ("Server backups", vec![export, validate, restore])
        }
        "restore" => {
            api19::require(offset == 0)?;
            let job = request
                .params
                .get("job")
                .filter(|id| !id.is_empty() && id.len() <= 256)
                .ok_or(Failure::InvalidLink)?;
            let data = api19::query(
                &client,
                "query PlatformRestoreStatus($id:String!){restoreStatus(id:$id){state mangaProgress totalManga}}",
                json!({"id":job}),
            )?;
            let status = api19::object(&data, "restoreStatus")?;
            let state = api19::text(status, "state")?;
            let mut row = row(
                "status",
                match state {
                    "SUCCESS" => "Server restore completed",
                    "FAILURE" => "Server restore failed",
                    "IDLE" => "Server restore idle",
                    _ => "Server restore in progress",
                },
            );
            match state {
                "SUCCESS" => row.status = RowStatus::Success,
                "FAILURE" => row.status = RowStatus::Error,
                "RESTORING_CATEGORIES"
                | "RESTORING_MANGA"
                | "RESTORING_META"
                | "RESTORING_SETTINGS" => {
                    polling = true;
                    row.detail = Some(state.into());
                }
                "IDLE" => {
                    row.subtitle = Some("The server has not reported a terminal result.".into())
                }
                _ => return Err(Failure::Unreadable),
            }
            footer=Some("Only the server's terminal SUCCESS establishes restore completion. Progress counters are not backup integrity evidence.".into());
            ("Restore status", vec![row])
        }
        "trackers" => {
            let data = api19::query(&client, trackers::TRACKERS, json!({}))?;
            let connection: Connection<Value> = api19::field(data, "trackers")?;
            api19::complete(&connection)?;
            let mut rows = Vec::new();
            for tracker in connection.nodes {
                let id = api19::int(&tracker, "id")?.to_string();
                let mut row = row(&id, api19::text(&tracker, "name")?);
                row.subtitle = Some(
                    if api19::boolean(&tracker, "isLoggedIn")? {
                        "Server reports signed in (account identity unavailable)"
                    } else {
                        "Signed out"
                    }
                    .into(),
                );
                navigate(
                    &mut row,
                    "tracker",
                    BTreeMap::from([("tracker".into(), id)]),
                );
                rows.push(row);
            }
            let (rows, cursor) = window(rows, offset, limit)?;
            next = cursor;
            footer = Some(trackers::LIMITATION.into());
            ("Server trackers", rows)
        }
        "tracker" => {
            api19::require(offset == 0)?;
            let id = api19::decimal(request.params.get("tracker").ok_or(Failure::InvalidLink)?)?;
            let tracker = trackers::read(&client, id)?;
            let mut status = row("status", api19::text(&tracker, "name")?);
            status.subtitle = Some(
                if api19::boolean(&tracker, "isLoggedIn")? {
                    "Server reports signed in; account identity unavailable"
                } else {
                    "Signed out"
                }
                .into(),
            );
            status.actions = trackers::auth_actions(id);
            let mut browser = row("official", "Authorize in the official server interface");
            browser.subtitle=Some("Complete the selected tracker sign-in there, return to Ito, then explicitly check account status. Opening or returning from the browser does not establish login success.".into());
            browser.navigation = Some(Navigation::ServerLink {
                relative_path: String::new(),
            });
            browser.accessory = Accessory::Chevron;
            footer = Some(trackers::LIMITATION.into());
            ("Tracker account", vec![status, browser])
        }
        "tracker_search" => {
            let tracker =
                api19::decimal(request.params.get("tracker").ok_or(Failure::InvalidLink)?)?;
            api19::manga(&client, &actions::entry_from_params(&request.params)?)?;
            let query = request.params.get("query").ok_or(Failure::InvalidLink)?;
            let found = trackers::search(&client, tracker, query)?;
            let mut rows = Vec::new();
            for found in found {
                let remote = api19::text(&found, "remoteId")?;
                let mut row = row(remote, api19::text(&found, "title")?);
                row.subtitle = Some(api19::text(&found, "displayScore")?.into());
                row.actions = vec![trackers::bind_descriptor(&client, tracker)?];
                rows.push(row);
            }
            let (rows, cursor) = window(rows, offset, limit)?;
            next = cursor;
            footer = Some(trackers::LIMITATION.into());
            ("Tracker search results", rows)
        }
        "tracker_records" => {
            let records =
                trackers::records(&client, &actions::entry_from_params(&request.params)?)?;
            let mut rows = Vec::new();
            for record in records {
                let mut row = row(
                    &api19::int(&record, "id")?.to_string(),
                    "Server tracker link",
                );
                row.subtitle = Some(format!(
                    "Tracker {} · rating {}",
                    api19::int(&record, "trackerId")?,
                    api19::text(&record, "displayScore")?
                ));
                row.actions = trackers::record_actions(&client, &record)?;
                rows.push(row);
            }
            let (rows, cursor) = window(rows, offset, limit)?;
            next = cursor;
            footer = Some(trackers::LIMITATION.into());
            ("Tracker links", rows)
        }
        _ => return Err(Failure::InvalidLink),
    };
    let mut page = page_shell(title, rows, actions::page_actions(&request.page_id)?);
    page.next_cursor = next;
    page.footer = footer;
    if polling {
        page.refresh = RefreshPolicy::Poll { interval_s: 5 };
    }
    if request.page_id == "extensions" {
        page.search = Some(SearchSpec {
            placeholder: "Search extensions".into(),
            min_chars: 0,
        });
    }
    // Apply the same validators as the exported envelopes, even for direct native callers.
    use ito_rs::wire::Envelope;
    page.validate().map_err(|_| Failure::Unreadable)?;
    Ok(page)
}
