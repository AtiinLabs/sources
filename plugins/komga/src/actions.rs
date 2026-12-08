//! The actions Ito offers for Komga.
//!
//! - A **series** can be marked read or unread for the signed-in user, and an administrator can
//!   have Komga analyze it or refresh its metadata.
//! - A **book** (a chapter) can be analyzed or have its metadata refreshed, by an administrator.
//! - A **library** row on the Libraries page can be scanned, deep scanned, analyzed, have its
//!   metadata refreshed or its trash emptied, by an administrator.
//! - The **server** (the source, and the Server page) can have its task queue cleared.
//!
//! Everything but marking a series read or unread runs on the server: Komga answers with an
//! empty 202 meaning the job was queued, so the result is [`ActionOutcome::Started`] and the
//! plugin never reports a job as finished. Komga also answers 202 for some series and libraries
//! that don't exist, so the target is read first.
//!
//! Administrator-only actions are offered disabled, with the reason, to an account that is not
//! one, and enabled when the server cannot say (see [`Access`]). A request is never refused on
//! the strength of that earlier read; Komga's own 403 is reported as the administrator
//! requirement.

use ito_rs::Error;
use ito_rs::actions::{
    ActionDescriptor, ActionEffect, ActionOutcome, ActionRequest, ActionResult, ActionRisk,
    ActionTarget, Confirmation, SystemIcon,
};
use ito_rs::sync::{MediaKindWire, SyncTopic};

use crate::account::{self, ADMIN_ONLY_REASON, Access};
use crate::api::{self, Client, ItemJob, LibraryJob};
use crate::dto::SeriesDto;
use crate::error::{self, Failure, Result};
use crate::host::Host;
use crate::management::{LIBRARIES, SERVER};

/// Looks for new, changed and removed files in a library.
pub const SCAN: &str = "library.scan";
/// Re-reads every file in a library, changed or not.
pub const SCAN_DEEP: &str = "library.scan_deep";
/// Re-analyzes every book in a library.
pub const LIBRARY_ANALYZE: &str = "library.analyze";
/// Re-reads the metadata of every book and series in a library.
pub const LIBRARY_REFRESH_METADATA: &str = "library.refresh_metadata";
/// Permanently removes what a library has in Komga's trash.
pub const EMPTY_TRASH: &str = "library.empty_trash";
/// Marks every book of a series read for the signed-in user.
pub const SERIES_MARK_READ: &str = "series.mark_read";
/// Deletes the signed-in user's progress on every book of a series.
pub const SERIES_MARK_UNREAD: &str = "series.mark_unread";
/// Re-analyzes a series.
pub const SERIES_ANALYZE: &str = "series.analyze";
/// Re-reads a series' metadata.
pub const SERIES_REFRESH_METADATA: &str = "series.refresh_metadata";
/// Re-analyzes a book.
pub const BOOK_ANALYZE: &str = "book.analyze";
/// Re-reads a book's metadata.
pub const BOOK_REFRESH_METADATA: &str = "book.refresh_metadata";
/// Drops every task waiting in the server's queue.
pub const CLEAR_QUEUE: &str = "queue.clear";

const ALL: [&str; 12] = [
    SCAN,
    SCAN_DEEP,
    LIBRARY_ANALYZE,
    LIBRARY_REFRESH_METADATA,
    EMPTY_TRASH,
    SERIES_MARK_READ,
    SERIES_MARK_UNREAD,
    SERIES_ANALYZE,
    SERIES_REFRESH_METADATA,
    BOOK_ANALYZE,
    BOOK_REFRESH_METADATA,
    CLEAR_QUEUE,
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
    if !access.may_administer() {
        action.enabled = false;
        action.disabled_reason = Some(ADMIN_ONLY_REASON.into());
    }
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
            SCAN_DEEP,
            "Deep scan",
            "Re-read every file, even ones that haven't changed.",
            SystemIcon::Refresh,
            ActionRisk::StateChanging,
            confirmation(
                "Deep scan this library?",
                "Komga will re-read every file in the library. That can take a long time and keep the server busy.",
                "Start deep scan",
            ),
        ),
        descriptor(
            LIBRARY_ANALYZE,
            "Analyze library",
            "Re-read the pages and format of every book.",
            SystemIcon::Gear,
            ActionRisk::StateChanging,
            None,
        ),
        descriptor(
            LIBRARY_REFRESH_METADATA,
            "Refresh metadata",
            "Re-read the metadata stored in the files.",
            SystemIcon::Refresh,
            ActionRisk::StateChanging,
            None,
        ),
        descriptor(
            EMPTY_TRASH,
            "Empty trash",
            "Remove the books and series Komga moved to its trash.",
            SystemIcon::Trash,
            ActionRisk::Destructive,
            confirmation(
                "Empty this library's trash?",
                "Komga will permanently remove the books and series in this library that it already moved to its trash. That can't be undone.",
                "Empty trash",
            ),
        ),
    ]
    .into_iter()
    .map(|action| administrators_only(action, access))
    .collect()
}

/// The actions for a series.
pub fn entry_actions(access: Access) -> Vec<ActionDescriptor> {
    vec![
        descriptor(
            SERIES_MARK_READ,
            "Mark series read",
            "Mark every book read on Komga.",
            SystemIcon::Checkmark,
            ActionRisk::StateChanging,
            None,
        ),
        descriptor(
            SERIES_MARK_UNREAD,
            "Mark series unread",
            "Reset every book to unread on Komga.",
            SystemIcon::Minus,
            ActionRisk::Destructive,
            confirmation(
                "Mark this series unread?",
                "Komga will delete your reading progress on every book of this series, including the page you were on. Other Komga users' progress isn't touched.",
                "Mark unread",
            ),
        ),
        administrators_only(
            descriptor(
                SERIES_ANALYZE,
                "Analyze series",
                "Re-read the pages and format of its books.",
                SystemIcon::Gear,
                ActionRisk::StateChanging,
                None,
            ),
            access,
        ),
        administrators_only(
            descriptor(
                SERIES_REFRESH_METADATA,
                "Refresh metadata",
                "Re-read the metadata stored in its files.",
                SystemIcon::Refresh,
                ActionRisk::StateChanging,
                None,
            ),
            access,
        ),
    ]
}

/// The actions for a book.
pub fn chapter_actions(access: Access) -> Vec<ActionDescriptor> {
    vec![
        administrators_only(
            descriptor(
                BOOK_ANALYZE,
                "Analyze book",
                "Re-read its pages and format.",
                SystemIcon::Gear,
                ActionRisk::StateChanging,
                None,
            ),
            access,
        ),
        administrators_only(
            descriptor(
                BOOK_REFRESH_METADATA,
                "Refresh metadata",
                "Re-read the metadata stored in its file.",
                SystemIcon::Refresh,
                ActionRisk::StateChanging,
                None,
            ),
            access,
        ),
    ]
}

/// The actions for the server as a whole.
pub fn source_actions(access: Access) -> Vec<ActionDescriptor> {
    vec![administrators_only(
        descriptor(
            CLEAR_QUEUE,
            "Clear task queue",
            "Drop every task waiting on the server.",
            SystemIcon::Stop,
            ActionRisk::Destructive,
            confirmation(
                "Clear Komga's task queue?",
                "Komga will drop every task still waiting in its queue, including scans, analyses and refreshes other users started. This affects everyone on the server.",
                "Clear queue",
            ),
        ),
        access,
    )]
}

/// The actions for a target. Only a target that has some reads the account's role.
pub fn list(host: &impl Host, target: &ActionTarget) -> Result<Vec<ActionDescriptor>> {
    let offer: fn(Access) -> Vec<ActionDescriptor> = match target {
        ActionTarget::Row { page_id, .. } if page_id == LIBRARIES => library_actions,
        ActionTarget::Entry { .. } => entry_actions,
        ActionTarget::Chapter { .. } => chapter_actions,
        ActionTarget::Source => source_actions,
        ActionTarget::Page { page_id, .. } if page_id == SERVER => source_actions,
        _ => return Ok(Vec::new()),
    };
    let client = Client::connect(host)?;
    Ok(offer(account::access(&client)?))
}

/// What a request asks Komga to do, once its target, action and confirmation check out.
enum Plan<'a> {
    Library {
        id: &'a str,
        job: LibraryJob,
    },
    SeriesRead {
        id: &'a str,
        read: bool,
    },
    SeriesJob {
        id: &'a str,
        job: ItemJob,
    },
    BookJob {
        series: &'a str,
        id: &'a str,
        job: ItemJob,
    },
    ClearQueue,
}

/// Runs the selected action. Everything is checked before credentials are read.
pub fn run(host: &impl Host, request: ActionRequest) -> Result<ActionResult> {
    let plan = plan(&request)?;
    execute(&Client::connect(host)?, plan)
}

fn plan(request: &ActionRequest) -> Result<Plan<'_>> {
    if request.v != 1 || !request.inputs.is_empty() || request.continuation.is_some() {
        return Err(invalid());
    }
    let action = request.action_id.as_str();
    if !ALL.contains(&action) {
        return Err(Failure::Other(Error::Unsupported));
    }
    // The host confirms before it asks; a request that skipped that does nothing.
    let confirms = matches!(
        action,
        SCAN_DEEP | EMPTY_TRASH | SERIES_MARK_UNREAD | CLEAR_QUEUE
    );
    if confirms && !request.confirmed {
        return Err(invalid());
    }
    let plan = match (&request.target, action) {
        (
            ActionTarget::Row {
                page_id, row_id, ..
            },
            _,
        ) if page_id == LIBRARIES => {
            let job = match action {
                SCAN => LibraryJob::Scan,
                SCAN_DEEP => LibraryJob::DeepScan,
                LIBRARY_ANALYZE => LibraryJob::Analyze,
                LIBRARY_REFRESH_METADATA => LibraryJob::RefreshMetadata,
                EMPTY_TRASH => LibraryJob::EmptyTrash,
                _ => return Err(invalid()),
            };
            Plan::Library { id: row_id, job }
        }
        (ActionTarget::Entry { entry }, SERIES_MARK_READ | SERIES_MARK_UNREAD) => {
            require_manga(&entry.kind)?;
            Plan::SeriesRead {
                id: &entry.key,
                read: action == SERIES_MARK_READ,
            }
        }
        (ActionTarget::Entry { entry }, SERIES_ANALYZE | SERIES_REFRESH_METADATA) => {
            require_manga(&entry.kind)?;
            Plan::SeriesJob {
                id: &entry.key,
                job: item_job(action == SERIES_ANALYZE),
            }
        }
        (ActionTarget::Chapter { entry, chapter }, BOOK_ANALYZE | BOOK_REFRESH_METADATA) => {
            require_manga(&entry.kind)?;
            api::validate_book_key(&entry.key)?;
            Plan::BookJob {
                series: &entry.key,
                id: &chapter.key,
                job: item_job(action == BOOK_ANALYZE),
            }
        }
        (ActionTarget::Source, CLEAR_QUEUE) => Plan::ClearQueue,
        (ActionTarget::Page { page_id, .. }, CLEAR_QUEUE) if page_id == SERVER => Plan::ClearQueue,
        _ => return Err(invalid()),
    };
    match &plan {
        Plan::Library { id, .. } | Plan::SeriesRead { id, .. } | Plan::SeriesJob { id, .. } => {
            api::validate_book_key(id)?;
        }
        Plan::BookJob { id, .. } => api::validate_book_key(id)?,
        Plan::ClearQueue => {}
    }
    Ok(plan)
}

fn item_job(analyze: bool) -> ItemJob {
    if analyze {
        ItemJob::Analyze
    } else {
        ItemJob::RefreshMetadata
    }
}

fn require_manga(kind: &MediaKindWire) -> Result<()> {
    if *kind == MediaKindWire::Manga {
        Ok(())
    } else {
        Err(invalid())
    }
}

fn execute(client: &Client<'_, impl Host>, plan: Plan<'_>) -> Result<ActionResult> {
    match plan {
        Plan::Library { id, job } => {
            // Komga answers a queued analysis for a library that isn't there with a 202.
            client.library(id)?;
            client.queue_library_job(id, job)?;
            Ok(started(match job {
                LibraryJob::Scan | LibraryJob::DeepScan => {
                    "Komga accepted the scan. It runs on the server, so new books can take a while to appear."
                }
                LibraryJob::Analyze => {
                    "Komga accepted the analysis. It runs on the server, and Komga doesn't report when it finishes."
                }
                LibraryJob::RefreshMetadata => {
                    "Komga accepted the metadata refresh. It runs on the server, and Komga doesn't report when it finishes."
                }
                LibraryJob::EmptyTrash => {
                    "Komga accepted the request to empty the trash. It runs on the server, and Komga doesn't report when it finishes."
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
        Plan::SeriesJob { id, job } => {
            // Komga answers a queued job for a series that isn't there with a 202.
            existing_series(client, id)?;
            client.queue_series_job(id, job)?;
            Ok(started(match job {
                ItemJob::Analyze => "Komga accepted the analysis.",
                ItemJob::RefreshMetadata => "Komga accepted the metadata refresh.",
            }))
        }
        Plan::BookJob { series, id, job } => {
            let book = client.book(id)?;
            if book.id != id || book.series_id != series {
                return Err(error::refused(
                    "chapter.not_in_entry",
                    "That chapter isn't part of this title on Komga.",
                ));
            }
            client.queue_book_job(id, job)?;
            Ok(started(match job {
                ItemJob::Analyze => "Komga accepted the analysis.",
                ItemJob::RefreshMetadata => "Komga accepted the metadata refresh.",
            }))
        }
        Plan::ClearQueue => match client.clear_task_queue()? {
            Some(0) => Ok(result(
                ActionOutcome::NoChange,
                "Komga's task queue was already empty.".into(),
                Vec::new(),
            )),
            Some(count) => Ok(result(
                ActionOutcome::Done,
                format!(
                    "Komga dropped {count} queued {}.",
                    if count == 1 { "task" } else { "tasks" }
                ),
                Vec::new(),
            )),
            None => Ok(result(
                ActionOutcome::Done,
                "Komga cleared its task queue.".into(),
                Vec::new(),
            )),
        },
    }
}

/// The series, provided Komga still has it outside its trash.
fn existing_series(client: &Client<'_, impl Host>, id: &str) -> Result<SeriesDto> {
    let series = client.series(id)?;
    if series.id != id || series.deleted {
        return Err(Failure::Other(Error::NotFound(
            "Komga couldn't find that series. It may have been removed.".to_owned(),
        )));
    }
    Ok(series)
}

fn mark_read(client: &Client<'_, impl Host>, series: &SeriesDto) -> Result<ActionResult> {
    if series.books_count == 0
        || (series.books_unread_count == 0 && series.books_in_progress_count == 0)
    {
        return Ok(result(
            ActionOutcome::NoChange,
            "Every book in this series is already read on Komga.".into(),
            Vec::new(),
        ));
    }
    client.mark_series_read(&series.id)?;
    Ok(result(
        ActionOutcome::Done,
        "Komga marked every book in this series read.".into(),
        pull_progress(),
    ))
}

fn mark_unread(client: &Client<'_, impl Host>, series: &SeriesDto) -> Result<ActionResult> {
    if series.books_read_count == 0 && series.books_in_progress_count == 0 {
        return Ok(result(
            ActionOutcome::NoChange,
            "No book in this series has reading progress on Komga.".into(),
            Vec::new(),
        ));
    }
    client.mark_series_unread(&series.id)?;
    Ok(result(
        ActionOutcome::Done,
        "Komga reset every book in this series to unread.".into(),
        pull_progress(),
    ))
}

/// Asks the host to read Komga's progress back, so Ito shows what the server now holds.
fn pull_progress() -> Vec<ActionEffect> {
    vec![ActionEffect::PullSync {
        topics: vec![SyncTopic::ReadState, SyncTopic::PageProgress],
    }]
}

/// A job Komga queued: started, never finished.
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
        "Ito sent Komga an action this plugin can't run.",
    )
}
