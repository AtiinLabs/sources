//! The actions Ito offers for Komga: starting a library scan from the Libraries page.
//!
//! A scan runs on the server. Komga answers a request with an empty 202 that means the scan was
//! queued, so the result is [`ActionOutcome::Started`]; the plugin never reports a scan as
//! finished.

use ito_rs::Error;
use ito_rs::actions::{
    ActionDescriptor, ActionOutcome, ActionRequest, ActionResult, ActionRisk, ActionTarget,
    Confirmation, SystemIcon,
};

use crate::api::Client;
use crate::error::{self, Failure, Result};
use crate::host::Host;
use crate::management::LIBRARIES;

/// Looks for new, changed and removed files in a library.
pub const SCAN: &str = "library.scan";
/// Re-reads every file in a library, changed or not.
pub const SCAN_DEEP: &str = "library.scan_deep";

/// The actions for one library row.
pub fn library_actions() -> Vec<ActionDescriptor> {
    vec![
        ActionDescriptor {
            id: SCAN.into(),
            title: "Scan library".into(),
            subtitle: Some("Look for new and changed files.".into()),
            icon: Some(SystemIcon::Refresh),
            risk: ActionRisk::StateChanging,
            confirm: None,
            inputs: Vec::new(),
            enabled: true,
            disabled_reason: None,
        },
        ActionDescriptor {
            id: SCAN_DEEP.into(),
            title: "Deep scan".into(),
            subtitle: Some("Re-read every file, even ones that haven't changed.".into()),
            icon: Some(SystemIcon::Refresh),
            risk: ActionRisk::StateChanging,
            confirm: Some(Confirmation {
                title: "Deep scan this library?".into(),
                message: "Komga will re-read every file in the library. That can take a long time and keep the server busy.".into(),
                confirm_label: "Start deep scan".into(),
            }),
            inputs: Vec::new(),
            enabled: true,
            disabled_reason: None,
        },
    ]
}

/// The actions for a target: scans for a library row, nothing anywhere else.
pub fn list(target: &ActionTarget) -> Vec<ActionDescriptor> {
    match target {
        ActionTarget::Row { page_id, .. } if page_id == LIBRARIES => library_actions(),
        _ => Vec::new(),
    }
}

/// Runs the selected action. Everything is checked before credentials are read.
pub fn run(host: &impl Host, request: ActionRequest) -> Result<ActionResult> {
    let ActionTarget::Row {
        page_id, row_id, ..
    } = &request.target
    else {
        return Err(invalid());
    };
    if request.v != 1
        || page_id != LIBRARIES
        || !request.inputs.is_empty()
        || request.continuation.is_some()
    {
        return Err(invalid());
    }
    let deep = match request.action_id.as_str() {
        SCAN => false,
        SCAN_DEEP => {
            // The host confirms before it asks; a request that skipped that does nothing.
            if !request.confirmed {
                return Err(invalid());
            }
            true
        }
        _ => return Err(Failure::Other(Error::Unsupported)),
    };
    crate::api::validate_book_key(row_id)?;
    Client::connect(host)?.scan_library(row_id, deep)?;
    Ok(ActionResult {
        v: 1,
        outcome: ActionOutcome::Started,
        message: Some(
            "Komga accepted the scan. It runs on the server, so new books can take a while to appear."
                .into(),
        ),
        effects: Vec::new(),
    })
}

fn invalid() -> Failure {
    error::refused(
        "request.invalid",
        "Ito sent Komga an action this plugin can't run.",
    )
}
