//! The actions Ito offers for Kavita.
//!
//! - A **series** can be marked read or unread, put on or taken off the user's Want to Read
//!   list, added to one of the user's collections or reading lists, and, by an administrator,
//!   scanned, have its metadata refreshed or be analyzed.
//! - A **library** row on the Libraries page can be scanned or have its metadata refreshed,
//!   each optionally forced, by an administrator.
//! - The **server** (the source, and the Server page) can be scanned, backed up, cleaned up,
//!   have its cache emptied or its files analyzed, by an administrator.
//!
//! Every job runs on the server: Kavita answers 200 once the job is queued, so the result is
//! [`ActionOutcome::Started`] and the plugin never reports a job as finished. Kavita also
//! answers 200 for a series or library that does not exist, so the target is read first. Kavita
//! has no endpoint that clears or lists its task queue, so neither is offered.
//!
//! Administrator-only actions are offered disabled, with the reason, to an account that is not
//! one. A request is never refused on the strength of that earlier read; Kavita's own 403 is
//! reported as the administrator requirement.

use std::collections::BTreeMap;

use ito_rs::Error;
use ito_rs::actions::{
    ActionDescriptor, ActionEffect, ActionInput, ActionOutcome, ActionRequest, ActionResult,
    ActionRisk, ActionTarget, ChoiceOption, Confirmation, InputValue, SystemIcon,
};
use ito_rs::sync::{MediaKindWire, SyncTopic};

use crate::account::{self, ADMIN_ONLY_REASON, Access, READ_ONLY_REASON};
use crate::api::{self, Client, LibraryJob, SeriesJob, ServerJob, Sharing};
use crate::dto::SeriesDto;
use crate::error::{self, Failure, Result};
use crate::host::Host;
use crate::management::{LIBRARIES, SERVER};

/// Looks for new, changed and removed files in a library.
pub const SCAN: &str = "library.scan";
/// Re-reads every file in a library, changed or not.
pub const FORCE_SCAN: &str = "library.force_scan";
/// Re-reads the metadata and covers of a library's series.
pub const LIBRARY_REFRESH_METADATA: &str = "library.refresh_metadata";
/// Re-reads them even where nothing changed.
pub const LIBRARY_FORCE_REFRESH_METADATA: &str = "library.force_refresh_metadata";
/// Marks every chapter of a series read for the signed-in user.
pub const SERIES_MARK_READ: &str = "series.mark_read";
/// Resets every chapter of a series to unread for the signed-in user.
pub const SERIES_MARK_UNREAD: &str = "series.mark_unread";
/// Puts a series on the signed-in user's Want to Read list.
pub const SERIES_WANT: &str = "series.want";
/// Takes a series off the signed-in user's Want to Read list.
pub const SERIES_UNWANT: &str = "series.unwant";
/// Adds a series to one of the signed-in user's collections.
pub const SERIES_ADD_TO_COLLECTION: &str = "series.add_to_collection";
/// Appends a series to one of the signed-in user's reading lists.
pub const SERIES_ADD_TO_READING_LIST: &str = "series.add_to_reading_list";
/// Looks for new, changed and removed files of a series.
pub const SERIES_SCAN: &str = "series.scan";
/// Re-reads a series' metadata and covers.
pub const SERIES_REFRESH_METADATA: &str = "series.refresh_metadata";
/// Re-analyzes a series' files.
pub const SERIES_ANALYZE: &str = "series.analyze";
/// Scans every library.
pub const SERVER_SCAN_ALL: &str = "server.scan_all";
/// Re-analyzes every file.
pub const SERVER_ANALYZE_FILES: &str = "server.analyze_files";
/// Empties Kavita's cache directory.
pub const SERVER_CLEAR_CACHE: &str = "server.clear_cache";
/// Removes temporary files and stale records.
pub const SERVER_CLEANUP: &str = "server.cleanup";
/// Backs up the database.
pub const SERVER_BACKUP: &str = "server.backup";

/// The input that carries the collection a series is added to.
const COLLECTION_INPUT: &str = "collection";
/// The input that carries the reading list a series is appended to.
const READING_LIST_INPUT: &str = "reading_list";

/// Collections or reading lists offered as choices; a user with more picks them in Kavita.
const MAX_CHOICES: i32 = 100;

const ALL: [&str; 18] = [
    SCAN,
    FORCE_SCAN,
    LIBRARY_REFRESH_METADATA,
    LIBRARY_FORCE_REFRESH_METADATA,
    SERIES_MARK_READ,
    SERIES_MARK_UNREAD,
    SERIES_WANT,
    SERIES_UNWANT,
    SERIES_ADD_TO_COLLECTION,
    SERIES_ADD_TO_READING_LIST,
    SERIES_SCAN,
    SERIES_REFRESH_METADATA,
    SERIES_ANALYZE,
    SERVER_SCAN_ALL,
    SERVER_ANALYZE_FILES,
    SERVER_CLEAR_CACHE,
    SERVER_CLEANUP,
    SERVER_BACKUP,
];

fn descriptor(
    id: &str,
    title: &str,
    subtitle: &str,
    icon: SystemIcon,
    risk: ActionRisk,
    confirm: Option<Confirmation>,
) -> ActionDescriptor {
    ActionDescriptor {
        id: id.into(),
        title: title.into(),
        subtitle: Some(subtitle.into()),
        icon: Some(icon),
        risk,
        confirm,
        inputs: Vec::new(),
        enabled: true,
        disabled_reason: None,
    }
}

fn confirmation(title: &str, message: &str, confirm_label: &str) -> Option<Confirmation> {
    Some(Confirmation {
        title: title.into(),
        message: message.into(),
        confirm_label: confirm_label.into(),
    })
}

/// Offers `action` only to an account that may run it: disabled, with the reason, otherwise.
fn administrators_only(mut action: ActionDescriptor, access: Access) -> ActionDescriptor {
    if !access.administrator {
        action.enabled = false;
        action.disabled_reason = Some(ADMIN_ONLY_REASON.into());
    }
    action
}

fn disabled(mut action: ActionDescriptor, reason: &str) -> ActionDescriptor {
    action.enabled = false;
    action.disabled_reason = Some(reason.into());
    action
}

/// The actions for one library row.
pub fn library_actions(access: Access) -> Vec<ActionDescriptor> {
    [
        descriptor(
            SCAN,
            "Scan library",
            "Look for new and changed files.",
            SystemIcon::Refresh,
            ActionRisk::StateChanging,
            None,
        ),
        descriptor(
            FORCE_SCAN,
            "Force scan",
            "Re-read every file, even ones that haven't changed.",
            SystemIcon::Refresh,
            ActionRisk::StateChanging,
            confirmation(
                "Force scan this library?",
                "Kavita will re-read every file in the library. That can take a long time and keep the server busy.",
                "Start scan",
            ),
        ),
        descriptor(
            LIBRARY_REFRESH_METADATA,
            "Refresh metadata",
            "Re-read the metadata and covers of changed series.",
            SystemIcon::Refresh,
            ActionRisk::StateChanging,
            None,
        ),
        descriptor(
            LIBRARY_FORCE_REFRESH_METADATA,
            "Force refresh metadata",
            "Re-read the metadata and covers of every series.",
            SystemIcon::Gear,
            ActionRisk::StateChanging,
            confirmation(
                "Refresh every series in this library?",
                "Kavita will rebuild the metadata and covers of every series in the library. That can take a long time and keep the server busy.",
                "Start refresh",
            ),
        ),
    ]
    .into_iter()
    .map(|action| administrators_only(action, access))
    .collect()
}

/// What a series' action list needs to know about the account and the series.
pub struct SeriesContext {
    pub access: Access,
    /// Whether the series is on the signed-in user's Want to Read list.
    pub wanted: bool,
    /// The user's own collections, as choices.
    pub collections: Vec<ChoiceOption>,
    /// The user's own reading lists, as choices.
    pub reading_lists: Vec<ChoiceOption>,
}

/// The one choice an action asks the user for.
struct ChoiceInput<'a> {
    id: &'a str,
    title: &'a str,
    options: Vec<ChoiceOption>,
    /// Why the action is unavailable when `options` is empty.
    none_reason: &'a str,
}

/// `action` with its choice, or disabled with the reason when it cannot be offered.
fn with_choice(
    mut action: ActionDescriptor,
    input: ChoiceInput<'_>,
    access: Access,
) -> ActionDescriptor {
    if !access.may_edit_lists() {
        return disabled(action, READ_ONLY_REASON);
    }
    if input.options.is_empty() {
        return disabled(action, input.none_reason);
    }
    action.inputs = vec![ActionInput::Choice {
        id: input.id.into(),
        title: input.title.into(),
        options: input.options,
        default: None,
    }];
    action
}

/// The actions for a series.
pub fn entry_actions(context: SeriesContext) -> Vec<ActionDescriptor> {
    let SeriesContext {
        access,
        wanted,
        collections,
        reading_lists,
    } = context;
    let want = if wanted {
        descriptor(
            SERIES_UNWANT,
            "Remove from Want to Read",
            "Take it off your Kavita Want to Read list.",
            SystemIcon::Minus,
            ActionRisk::StateChanging,
            None,
        )
    } else {
        descriptor(
            SERIES_WANT,
            "Add to Want to Read",
            "Put it on your Kavita Want to Read list.",
            SystemIcon::Plus,
            ActionRisk::StateChanging,
            None,
        )
    };
    vec![
        descriptor(
            SERIES_MARK_READ,
            "Mark series read",
            "Mark every chapter read on Kavita.",
            SystemIcon::Checkmark,
            ActionRisk::StateChanging,
            None,
        ),
        descriptor(
            SERIES_MARK_UNREAD,
            "Mark series unread",
            "Reset every chapter to unread on Kavita.",
            SystemIcon::Minus,
            ActionRisk::Destructive,
            confirmation(
                "Mark this series unread?",
                "Kavita will reset your reading progress on every chapter of this series, including the page you were on. Other Kavita users' progress isn't touched. If you linked a tracker such as AniList or MyAnimeList in Kavita, Kavita may update it too.",
                "Mark unread",
            ),
        ),
        want,
        with_choice(
            descriptor(
                SERIES_ADD_TO_COLLECTION,
                "Add to collection",
                "Add it to one of your Kavita collections.",
                SystemIcon::Tray,
                ActionRisk::StateChanging,
                None,
            ),
            ChoiceInput {
                id: COLLECTION_INPUT,
                title: "Collection",
                options: collections,
                none_reason: "You have no Kavita collections yet. Create one in Kavita first.",
            },
            access,
        ),
        with_choice(
            descriptor(
                SERIES_ADD_TO_READING_LIST,
                "Add to reading list",
                "Append its chapters to one of your reading lists.",
                SystemIcon::Bookmark,
                ActionRisk::StateChanging,
                None,
            ),
            ChoiceInput {
                id: READING_LIST_INPUT,
                title: "Reading list",
                options: reading_lists,
                none_reason: "You have no Kavita reading lists yet. Create one in Kavita first.",
            },
            access,
        ),
        administrators_only(
            descriptor(
                SERIES_SCAN,
                "Scan series",
                "Look for new and changed files.",
                SystemIcon::Refresh,
                ActionRisk::StateChanging,
                None,
            ),
            access,
        ),
        administrators_only(
            descriptor(
                SERIES_REFRESH_METADATA,
                "Refresh metadata",
                "Re-read its metadata and covers.",
                SystemIcon::Refresh,
                ActionRisk::StateChanging,
                None,
            ),
            access,
        ),
        administrators_only(
            descriptor(
                SERIES_ANALYZE,
                "Analyze series",
                "Re-read the pages and format of its files.",
                SystemIcon::Gear,
                ActionRisk::StateChanging,
                None,
            ),
            access,
        ),
    ]
}

/// The actions for the server as a whole.
pub fn source_actions(access: Access) -> Vec<ActionDescriptor> {
    [
        descriptor(
            SERVER_SCAN_ALL,
            "Scan all libraries",
            "Look for new and changed files in every library.",
            SystemIcon::Refresh,
            ActionRisk::StateChanging,
            None,
        ),
        descriptor(
            SERVER_BACKUP,
            "Back up database",
            "Write a backup of Kavita's database.",
            SystemIcon::Download,
            ActionRisk::StateChanging,
            None,
        ),
        descriptor(
            SERVER_ANALYZE_FILES,
            "Analyze files",
            "Re-read the pages and format of every file.",
            SystemIcon::Gear,
            ActionRisk::StateChanging,
            confirmation(
                "Analyze every file?",
                "Kavita will re-read every file on the server. That can take a long time and keep the server busy for everyone.",
                "Start analysis",
            ),
        ),
        descriptor(
            SERVER_CLEAR_CACHE,
            "Clear cache",
            "Empty Kavita's cache directory.",
            SystemIcon::Trash,
            ActionRisk::Destructive,
            confirmation(
                "Clear Kavita's cache?",
                "Kavita will delete its cached files, which readers rebuild as they go. This affects everyone on the server.",
                "Clear cache",
            ),
        ),
        descriptor(
            SERVER_CLEANUP,
            "Clean up",
            "Remove temporary files and stale records.",
            SystemIcon::Trash,
            ActionRisk::Destructive,
            confirmation(
                "Clean up Kavita?",
                "Kavita will remove temporary files, old backups and stale records. This affects everyone on the server.",
                "Clean up",
            ),
        ),
    ]
    .into_iter()
    .map(|action| administrators_only(action, access))
    .collect()
}

/// The actions for a target. Only a target that has some reads the account's role.
///
/// # Errors
///
/// Fails when the account or the target cannot be read from Kavita.
pub fn list(host: &impl Host, target: &ActionTarget) -> Result<Vec<ActionDescriptor>> {
    match target {
        ActionTarget::Row { page_id, .. } if page_id == LIBRARIES => {
            let client = Client::connect(host)?;
            Ok(library_actions(account::access(&client)?))
        }
        ActionTarget::Source => {
            let client = Client::connect(host)?;
            Ok(source_actions(account::access(&client)?))
        }
        ActionTarget::Page { page_id, .. } if page_id == SERVER => {
            let client = Client::connect(host)?;
            Ok(source_actions(account::access(&client)?))
        }
        ActionTarget::Entry { entry } if entry.kind == MediaKindWire::Manga => {
            let Ok(id) = api::parse_id(&entry.key) else {
                return Ok(Vec::new());
            };
            let client = Client::connect(host)?;
            let access = account::access(&client)?;
            let collections = if access.may_edit_lists() {
                client
                    .owned_collections()?
                    .iter()
                    .take(usize::try_from(MAX_CHOICES).unwrap_or_default())
                    .map(|collection| choice(collection.id, &collection.title))
                    .collect()
            } else {
                Vec::new()
            };
            let reading_lists = if access.may_edit_lists() {
                client
                    .reading_lists_page(1, MAX_CHOICES, Sharing::OwnOnly)?
                    .items
                    .iter()
                    .map(|list| choice(list.id, &list.title))
                    .collect()
            } else {
                Vec::new()
            };
            Ok(entry_actions(SeriesContext {
                access,
                wanted: client.is_wanted(id)?,
                collections,
                reading_lists,
            }))
        }
        _ => Ok(Vec::new()),
    }
}

fn choice(id: i64, title: &str) -> ChoiceOption {
    ChoiceOption {
        value: id.to_string(),
        label: match title.trim() {
            "" => id.to_string(),
            title => title.to_owned(),
        },
    }
}

/// What a request asks Kavita to do, once its target, action and confirmation check out.
enum Plan {
    Library { id: i64, job: LibraryJob },
    SeriesRead { id: i64, read: bool },
    SeriesWant { id: i64, want: bool },
    AddToCollection { series: i64, collection: i64 },
    AddToReadingList { series: i64, list: i64 },
    SeriesJob { id: i64, job: SeriesJob },
    Server { job: ServerJob },
}

/// Runs the selected action. Everything is checked before credentials are read.
///
/// # Errors
///
/// Fails for a malformed or unconfirmed request, a missing target, a role Kavita refuses, or a
/// write Kavita does not confirm.
pub fn run(host: &impl Host, request: ActionRequest) -> Result<ActionResult> {
    let plan = plan(&request)?;
    execute(&Client::connect(host)?, plan)
}

fn plan(request: &ActionRequest) -> Result<Plan> {
    if request.v != 1 || request.continuation.is_some() {
        return Err(invalid());
    }
    let action = request.action_id.as_str();
    if !ALL.contains(&action) {
        return Err(Failure::Other(Error::Unsupported));
    }
    // The host confirms before it asks; a request that skipped that does nothing.
    let confirms = matches!(
        action,
        FORCE_SCAN
            | LIBRARY_FORCE_REFRESH_METADATA
            | SERIES_MARK_UNREAD
            | SERVER_ANALYZE_FILES
            | SERVER_CLEAR_CACHE
            | SERVER_CLEANUP
    );
    if confirms && !request.confirmed {
        return Err(invalid());
    }
    let takes_input = matches!(
        action,
        SERIES_ADD_TO_COLLECTION | SERIES_ADD_TO_READING_LIST
    );
    if !takes_input && !request.inputs.is_empty() {
        return Err(invalid());
    }
    match (&request.target, action) {
        (
            ActionTarget::Row {
                page_id, row_id, ..
            },
            SCAN | FORCE_SCAN | LIBRARY_REFRESH_METADATA | LIBRARY_FORCE_REFRESH_METADATA,
        ) if page_id == LIBRARIES => Ok(Plan::Library {
            id: api::parse_id(row_id)?,
            job: match action {
                SCAN => LibraryJob::Scan,
                FORCE_SCAN => LibraryJob::ForceScan,
                LIBRARY_REFRESH_METADATA => LibraryJob::RefreshMetadata,
                _ => LibraryJob::ForceRefreshMetadata,
            },
        }),
        (ActionTarget::Entry { entry }, SERIES_MARK_READ | SERIES_MARK_UNREAD) => {
            Ok(Plan::SeriesRead {
                id: manga_key(&entry.kind, &entry.key)?,
                read: action == SERIES_MARK_READ,
            })
        }
        (ActionTarget::Entry { entry }, SERIES_WANT | SERIES_UNWANT) => Ok(Plan::SeriesWant {
            id: manga_key(&entry.kind, &entry.key)?,
            want: action == SERIES_WANT,
        }),
        (ActionTarget::Entry { entry }, SERIES_ADD_TO_COLLECTION) => Ok(Plan::AddToCollection {
            series: manga_key(&entry.kind, &entry.key)?,
            collection: chosen(&request.inputs, COLLECTION_INPUT)?,
        }),
        (ActionTarget::Entry { entry }, SERIES_ADD_TO_READING_LIST) => Ok(Plan::AddToReadingList {
            series: manga_key(&entry.kind, &entry.key)?,
            list: chosen(&request.inputs, READING_LIST_INPUT)?,
        }),
        (ActionTarget::Entry { entry }, SERIES_SCAN | SERIES_REFRESH_METADATA | SERIES_ANALYZE) => {
            Ok(Plan::SeriesJob {
                id: manga_key(&entry.kind, &entry.key)?,
                job: match action {
                    SERIES_SCAN => SeriesJob::Scan,
                    SERIES_REFRESH_METADATA => SeriesJob::RefreshMetadata,
                    _ => SeriesJob::Analyze,
                },
            })
        }
        (
            target,
            SERVER_SCAN_ALL | SERVER_ANALYZE_FILES | SERVER_CLEAR_CACHE | SERVER_CLEANUP
            | SERVER_BACKUP,
        ) if is_server(target) => Ok(Plan::Server {
            job: match action {
                SERVER_SCAN_ALL => ServerJob::ScanAll,
                SERVER_ANALYZE_FILES => ServerJob::AnalyzeFiles,
                SERVER_CLEAR_CACHE => ServerJob::ClearCache,
                SERVER_CLEANUP => ServerJob::Cleanup,
                _ => ServerJob::Backup,
            },
        }),
        _ => Err(invalid()),
    }
}

fn is_server(target: &ActionTarget) -> bool {
    match target {
        ActionTarget::Source => true,
        ActionTarget::Page { page_id, .. } => page_id == SERVER,
        _ => false,
    }
}

fn manga_key(kind: &MediaKindWire, key: &str) -> Result<i64> {
    if *kind != MediaKindWire::Manga {
        return Err(invalid());
    }
    api::parse_id(key)
}

/// The id of the option the user picked for `input`.
fn chosen(inputs: &BTreeMap<String, InputValue>, input: &str) -> Result<i64> {
    match (inputs.len(), inputs.get(input)) {
        (1, Some(InputValue::Choice { value })) => api::parse_id(value),
        _ => Err(invalid()),
    }
}

fn execute(client: &Client<'_, impl Host>, plan: Plan) -> Result<ActionResult> {
    match plan {
        Plan::Library { id, job } => {
            // Kavita answers a queued job for a library that isn't there with a 200.
            if !client.libraries()?.iter().any(|library| library.id == id) {
                return Err(not_found("Kavita couldn't find that library."));
            }
            client.queue_library_job(id, job)?;
            Ok(started(match job {
                LibraryJob::Scan | LibraryJob::ForceScan => {
                    "Kavita accepted the scan. It runs on the server, so new files can take a while to appear."
                }
                LibraryJob::RefreshMetadata | LibraryJob::ForceRefreshMetadata => {
                    "Kavita accepted the metadata refresh. It runs on the server, and Kavita doesn't report when it finishes."
                }
            }))
        }
        Plan::SeriesRead { id, read } => {
            let series = existing_series(client, id)?;
            if read {
                mark_read(client, &series)
            } else {
                mark_unread(client, &series)
            }
        }
        Plan::SeriesWant { id, want } => {
            existing_series(client, id)?;
            if client.is_wanted(id)? == want {
                return Ok(result(
                    ActionOutcome::NoChange,
                    if want {
                        "This series is already on your Want to Read list."
                    } else {
                        "This series isn't on your Want to Read list."
                    }
                    .into(),
                    Vec::new(),
                ));
            }
            if want {
                client.want(id)?;
            } else {
                client.unwant(id)?;
            }
            if error::after_write(client.is_wanted(id))? != want {
                return Err(error::unconfirmed_change());
            }
            Ok(result(
                ActionOutcome::Done,
                if want {
                    "Kavita added this series to your Want to Read list."
                } else {
                    "Kavita removed this series from your Want to Read list."
                }
                .into(),
                vec![ActionEffect::PullSync {
                    topics: vec![SyncTopic::Library],
                }],
            ))
        }
        Plan::AddToCollection { series, collection } => {
            existing_series(client, series)?;
            if !account::access(client)?.may_edit_lists() {
                return Err(error::refused("account.read_only", READ_ONLY_REASON));
            }
            // The write goes to one of the user's own collections and nothing else.
            let owned = client.owned_collections()?;
            let Some(target) = owned.iter().find(|candidate| candidate.id == collection) else {
                return Err(not_found("That collection isn't one of yours."));
            };
            if client.collection_series_ids(collection)?.contains(&series) {
                return Ok(result(
                    ActionOutcome::NoChange,
                    "This series is already in that collection.".into(),
                    Vec::new(),
                ));
            }
            let title = target.title.trim();
            client.add_to_collection(
                collection,
                if title.is_empty() {
                    "Collection"
                } else {
                    title
                },
                series,
            )?;
            if !error::after_write(client.collection_series_ids(collection))?.contains(&series) {
                return Err(error::unconfirmed_change());
            }
            Ok(result(
                ActionOutcome::Done,
                "Kavita added this series to the collection.".into(),
                vec![ActionEffect::PullSync {
                    topics: vec![SyncTopic::Categories],
                }],
            ))
        }
        Plan::AddToReadingList { series, list } => {
            existing_series(client, series)?;
            if !account::access(client)?.may_edit_lists() {
                return Err(error::refused("account.read_only", READ_ONLY_REASON));
            }
            let lists = client.reading_lists_page(1, MAX_CHOICES, Sharing::OwnOnly)?;
            if !lists.items.iter().any(|candidate| candidate.id == list) {
                return Err(not_found("That reading list isn't one of yours."));
            }
            let holds = |items: &[crate::dto::ReadingListItemDto]| {
                items.iter().any(|item| item.series_id == series)
            };
            if holds(&client.reading_list_items(list)?) {
                return Ok(result(
                    ActionOutcome::NoChange,
                    "This series is already in that reading list.".into(),
                    Vec::new(),
                ));
            }
            client.add_series_to_reading_list(list, series)?;
            if !holds(&error::after_write(client.reading_list_items(list))?) {
                return Err(error::unconfirmed_change());
            }
            Ok(result(
                ActionOutcome::Done,
                "Kavita added this series to the reading list.".into(),
                Vec::new(),
            ))
        }
        Plan::SeriesJob { id, job } => {
            // Kavita answers a queued job for a series that isn't there with a 200.
            let series = existing_series(client, id)?;
            client.queue_series_job(series.library_id, id, job)?;
            Ok(started(match job {
                SeriesJob::Scan => "Kavita accepted the scan.",
                SeriesJob::RefreshMetadata => "Kavita accepted the metadata refresh.",
                SeriesJob::Analyze => "Kavita accepted the analysis.",
            }))
        }
        Plan::Server { job } => {
            client.queue_server_job(job)?;
            Ok(started(match job {
                ServerJob::ScanAll => {
                    "Kavita accepted the scan. It runs on the server, so new files can take a while to appear."
                }
                ServerJob::AnalyzeFiles => {
                    "Kavita accepted the analysis. It runs on the server, and Kavita doesn't report when it finishes."
                }
                ServerJob::ClearCache => "Kavita accepted the request to clear its cache.",
                ServerJob::Cleanup => "Kavita accepted the cleanup.",
                ServerJob::Backup => {
                    "Kavita accepted the backup. It runs on the server, and Kavita doesn't report when it finishes."
                }
            }))
        }
    }
}

fn not_found(message: &str) -> Failure {
    Failure::Other(Error::NotFound(message.to_owned()))
}

/// The series, provided Kavita has it and this account can see it.
fn existing_series(client: &Client<'_, impl Host>, id: i64) -> Result<SeriesDto> {
    let series = client.series(id)?;
    if series.id != id {
        return Err(not_found(
            "Kavita couldn't find that series. It may have been removed.",
        ));
    }
    Ok(series)
}

fn mark_read(client: &Client<'_, impl Host>, series: &SeriesDto) -> Result<ActionResult> {
    if series.pages > 0 && series.pages_read >= series.pages {
        return Ok(result(
            ActionOutcome::NoChange,
            "Every chapter in this series is already read on Kavita.".into(),
            Vec::new(),
        ));
    }
    client.mark_series_read(series.id)?;
    let after = error::after_write(client.series(series.id))?;
    if after.pages > 0 && after.pages_read < after.pages {
        return Err(error::unconfirmed_change());
    }
    Ok(result(
        ActionOutcome::Done,
        "Kavita marked every chapter in this series read.".into(),
        pull_progress(),
    ))
}

fn mark_unread(client: &Client<'_, impl Host>, series: &SeriesDto) -> Result<ActionResult> {
    if series.pages_read == 0 {
        return Ok(result(
            ActionOutcome::NoChange,
            "No chapter in this series has reading progress on Kavita.".into(),
            Vec::new(),
        ));
    }
    client.mark_series_unread(series.id)?;
    if error::after_write(client.series(series.id))?.pages_read != 0 {
        return Err(error::unconfirmed_change());
    }
    Ok(result(
        ActionOutcome::Done,
        "Kavita reset every chapter in this series to unread.".into(),
        pull_progress(),
    ))
}

/// Asks the host to read Kavita's progress back, so Ito shows what the server now holds.
fn pull_progress() -> Vec<ActionEffect> {
    vec![ActionEffect::PullSync {
        topics: vec![SyncTopic::ReadState, SyncTopic::PageProgress],
    }]
}

/// A job Kavita queued: started, never finished.
fn started(message: &str) -> ActionResult {
    result(ActionOutcome::Started, message.into(), Vec::new())
}

fn result(outcome: ActionOutcome, message: String, effects: Vec<ActionEffect>) -> ActionResult {
    ActionResult {
        v: 1,
        outcome,
        message: Some(message),
        effects,
    }
}

fn invalid() -> Failure {
    error::refused(
        "request.invalid",
        "Ito sent Kavita an action this plugin can't run.",
    )
}
