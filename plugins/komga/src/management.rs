//! The Libraries page: the server's libraries, each with its scan actions.
//!
//! The page lists what the account can see. It is read when opened or refreshed and never
//! polled: a scan's 202 says the scan was queued, and Komga offers no completion to wait for.

use ito_rs::actions::SystemIcon;
use ito_rs::pages::{
    Accessory, Badge, EmptyState, Layout, ManagementEntry, ManagementIndex, ManagementPage,
    PageRequest, RefreshPolicy, Row, RowStatus, Section, Tone,
};

use crate::actions;
use crate::api::Client;
use crate::dto::LibraryDto;
use crate::error::{self, Failure, Result};
use crate::host::Host;

/// The id of the Libraries page, in the management index and in action targets.
pub const LIBRARIES: &str = "libraries";

/// Rows a page may hold in one response; the host asks for at most this many.
const MAX_ROWS: usize = 100;

pub fn index() -> ManagementIndex {
    ManagementIndex {
        v: 1,
        entries: vec![ManagementEntry {
            id: LIBRARIES.into(),
            title: "Libraries".into(),
            subtitle: Some("Scan your Komga libraries.".into()),
            icon: Some(SystemIcon::Folder),
            badge: None,
        }],
    }
}

pub fn page(host: &impl Host, request: &PageRequest) -> Result<ManagementPage> {
    if request.v != 1 || request.page_id != LIBRARIES {
        return Err(error::refused(
            "request.invalid",
            "Ito asked Komga for a page this plugin doesn't have.",
        ));
    }
    let offset: usize = match request.cursor.as_deref() {
        None => 0,
        Some(cursor) => cursor.parse().map_err(|_| invalid_cursor())?,
    };
    let limit = (request.limit as usize).clamp(1, MAX_ROWS);
    let libraries = Client::connect(host)?.libraries()?;
    if offset > libraries.len() {
        return Err(invalid_cursor());
    }
    let end = (offset + limit).min(libraries.len());
    let rows: Vec<Row> = libraries[offset..end].iter().map(row).collect();
    let empty = (libraries.is_empty()).then(|| EmptyState {
        title: "No libraries".into(),
        message: Some("This account can't see any Komga libraries.".into()),
        icon: Some(SystemIcon::Folder),
    });
    Ok(ManagementPage {
        v: 1,
        title: "Libraries".into(),
        subtitle: None,
        sections: vec![Section {
            id: "libraries".into(),
            title: None,
            footer: Some(
                "Starting a scan only asks Komga to begin. It runs on the server, and Komga doesn't report when it finishes."
                    .into(),
            ),
            layout: Layout::List,
            rows,
            actions: Vec::new(),
        }],
        search: None,
        filters: Vec::new(),
        actions: Vec::new(),
        refresh: RefreshPolicy::Manual,
        next_cursor: (end < libraries.len()).then(|| end.to_string()),
        empty,
        footer: None,
    })
}

fn invalid_cursor() -> Failure {
    error::refused(
        "cursor.invalid",
        "Ito asked Komga for a page that doesn't exist.",
    )
}

fn row(library: &LibraryDto) -> Row {
    let name = library.name.trim();
    Row {
        id: library.id.clone(),
        title: if name.is_empty() {
            library.id.clone()
        } else {
            name.to_owned()
        },
        subtitle: Some(library.root.clone()).filter(|root| !root.is_empty()),
        detail: None,
        image: None,
        badges: if library.unavailable {
            vec![Badge {
                text: "Unavailable".into(),
                tone: Tone::Warning,
            }]
        } else {
            Vec::new()
        },
        progress: None,
        status: if library.unavailable {
            RowStatus::Warning
        } else {
            RowStatus::Normal
        },
        accessory: Accessory::None,
        navigation: None,
        // A tap never starts a scan; the actions sit in the row's menu.
        primary_action: None,
        actions: actions::library_actions(),
    }
}
