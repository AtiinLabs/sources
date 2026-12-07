//! Native export, validation and restore transfers; the guest never receives file bytes.

use std::collections::BTreeMap;

use ito_rs::actions::{
    ActionEffect, ActionFile, ActionOutcome, ActionRequest, ActionResult, ActionRisk, Confirmation,
    FileSelection, HostStep, HostStepResult, HttpReceipt, MultipartField, MultipartFile,
    SecretValue, ServerRequest,
};
use ito_rs::net::NetResponse;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::actions;
use crate::api19;
use crate::error::{Failure, Result};
use crate::gql::{self, Client};
use crate::host::Host;

const MAX_BACKUP_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const CREATE: &str =
    "mutation PlatformBackup($input:CreateBackupInput!){createBackup(input:$input){url}}";
const VALIDATE: &str = "query($file:Upload!){validateBackup(input:{backup:$file}){missingSources{id name} missingTrackers{name}}}";
const RESTORE: &str = "mutation($file:Upload!){restoreBackup(input:{backup:$file}){id status{state mangaProgress totalManga}}}";

#[derive(Serialize, Deserialize)]
struct Token {
    invocation: String,
    binding: String,
    action: String,
    next_step: u32,
    stage: String,
    file: Option<ActionFile>,
}

pub fn selection() -> FileSelection {
    FileSelection {
        extensions: vec!["tachibk".into()],
        media_types: vec!["application/octet-stream".into()],
        max_bytes: MAX_BACKUP_BYTES,
    }
}

pub fn restore_confirmation() -> Confirmation {
    Confirmation {title:"Restore server backup?".into(),message:"This replaces server data and can change library entries, reading state, categories and server settings. The backup has been validated, but validation is not proof of integrity or a safe overwrite. Other server operations must remain paused until the restore reaches a terminal state.".into(),confirm_label:"Restore backup".into()}
}

pub fn run<H: Host>(client: &Client<'_, H>, request: &ActionRequest) -> Result<ActionResult> {
    let invocation = request
        .invocation_id
        .as_deref()
        .filter(|id| !id.is_empty() && id.len() <= 256)
        .ok_or(Failure::InvalidLink)?;
    if let Some(continuation) = &request.continuation {
        api19::require(
            request.inputs.is_empty() && continuation.token.expose_secret().len() <= 4096,
        )?;
        let mut token: Token = serde_json::from_str(continuation.token.expose_secret())
            .map_err(|_| Failure::InvalidLink)?;
        api19::require(
            token.invocation == invocation
                && token.binding == client.config().identity()
                && token.action == request.action_id
                && token.next_step == continuation.step,
        )?;
        if matches!(continuation.result, HostStepResult::Failed { .. }) {
            return Err(Failure::NotApplied(
                "The host step did not complete. A dispatched restore may still have changed the server; do not replay it.",
            ));
        }
        match (token.stage.as_str(), &continuation.result) {
            ("download", HostStepResult::Downloaded { file, status }) => {
                api19::require((200..300).contains(status))?;
                check_file(file)?;
                let step = HostStep::ShareFile {
                    file_handle: file.handle.clone(),
                };
                token.file = None;
                suspend(token, "share", step)
            }
            ("share", HostStepResult::Shared) => {
                let mut result = actions::done();
                result.message = Some(
                    "The server export was shared. This does not create or verify an Ito backup."
                        .into(),
                );
                Ok(result)
            }
            ("pick", HostStepResult::FilePicked { file }) => {
                check_file(file)?;
                token.file = Some(file.clone());
                let step = upload(client, file, false)?;
                suspend(token, "validate", step)
            }
            ("validate", HostStepResult::Uploaded { receipt }) => {
                let value = receipt_data(receipt)?;
                let validation = api19::object(&value, "validateBackup")?;
                let sources = api19::array(validation, "missingSources")?;
                let trackers = api19::array(validation, "missingTrackers")?;
                if token.action == "backup.validate" {
                    let mut result = actions::done();
                    result.message = Some(format!(
                        "Validation completed: {} missing sources, {} missing trackers. No server data was restored.",
                        sources.len(),
                        trackers.len()
                    ));
                    return Ok(result);
                }
                // Missing dependencies are shown before the separate destructive confirmation.
                let mut confirmation = restore_confirmation();
                confirmation.message = format!(
                    "Validation reported {} missing sources and {} missing trackers. {}",
                    sources.len(),
                    trackers.len(),
                    confirmation.message
                );
                suspend(
                    token,
                    "confirm",
                    HostStep::Confirm {
                        confirmation,
                        risk: ActionRisk::Destructive,
                    },
                )
            }
            ("confirm", HostStepResult::Confirmed) => {
                let file = token.file.as_ref().ok_or(Failure::InvalidLink)?;
                let step = upload(client, file, true)?;
                token.file = None;
                suspend(token, "restore", step)
            }
            ("restore", HostStepResult::Uploaded { receipt }) => {
                let value = receipt_data(receipt)?;
                let restored = api19::object(&value, "restoreBackup")?;
                let id = api19::text(restored, "id")?;
                api19::require(
                    !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control),
                )?;
                // Acceptance and terminal completion are intentionally separate, even if a
                // small restore already completed in the initial response.
                Ok(ActionResult {
                    v: 1,
                    outcome: ActionOutcome::Started,
                    message: Some(
                        "Server restore accepted. Check its status before making other changes."
                            .into(),
                    ),
                    effects: vec![ActionEffect::OpenPage {
                        page_id: "restore".into(),
                        params: BTreeMap::from([("job".into(), id.into())]),
                    }],
                })
            }
            _ => Err(Failure::InvalidLink),
        }
    } else {
        api19::require(request.inputs.is_empty())?;
        let token = Token {
            invocation: invocation.into(),
            binding: client.config().identity(),
            action: request.action_id.clone(),
            next_step: 0,
            stage: String::new(),
            file: None,
        };
        match request.action_id.as_str() {
            "backup.export" => {
                let value = api19::mutate(client, CREATE, json!({}))?;
                let path = api19::text(api19::object(&value, "createBackup")?, "url")?;
                let url = api19::transfer_url(client, path)?;
                let step = HostStep::Download {
                    request: server_request(client, url)?,
                    filename: "suwayomi-export.tachibk".into(),
                    max_bytes: MAX_BACKUP_BYTES,
                };
                suspend(token, "download", step)
            }
            "backup.validate" | "backup.restore" => suspend(
                token,
                "pick",
                HostStep::PickFile {
                    selection: selection(),
                },
            ),
            _ => Err(Failure::InvalidLink),
        }
    }
}

fn check_file(file: &ActionFile) -> Result<()> {
    api19::require(
        !file.handle.is_empty()
            && file.handle.len() <= 256
            && file.size_bytes > 0
            && file.size_bytes <= MAX_BACKUP_BYTES,
    )
}

fn suspend(mut token: Token, stage: &str, step: HostStep) -> Result<ActionResult> {
    token.stage = stage.into();
    token.next_step = token.next_step.checked_add(1).ok_or(Failure::InvalidLink)?;
    api19::require(token.next_step <= 8)?;
    let token = serde_json::to_string(&token).map_err(|_| Failure::Unreadable)?;
    api19::require(token.len() <= 4096)?;
    Ok(ActionResult::needs_host_step(step, SecretValue::new(token)))
}

pub fn server_request<H: Host>(client: &Client<'_, H>, url: String) -> Result<ServerRequest> {
    let headers = client
        .session()
        .headers()?
        .into_iter()
        .map(|(key, value)| (key, SecretValue::new(value)))
        .collect();
    Ok(ServerRequest {
        url: SecretValue::new(url),
        headers,
    })
}

fn upload<H: Host>(client: &Client<'_, H>, file: &ActionFile, restore: bool) -> Result<HostStep> {
    let operations =
        json!({"query":if restore {RESTORE} else {VALIDATE},"variables":{"file":null}});
    Ok(HostStep::MultipartUpload {
        request: server_request(client, format!("{}/api/graphql", client.base()))?,
        fields: vec![
            MultipartField {
                name: "operations".into(),
                value: SecretValue::new(operations.to_string()),
            },
            MultipartField {
                name: "map".into(),
                value: SecretValue::new(json!({"0":["variables.file"]}).to_string()),
            },
        ],
        file: MultipartFile {
            name: "0".into(),
            file_handle: file.handle.clone(),
            filename: "suwayomi-backup.tachibk".into(),
            media_type: "application/octet-stream".into(),
        },
    })
}

fn receipt_data(receipt: &HttpReceipt) -> Result<Value> {
    api19::require(receipt.body_utf8.expose_secret().len() <= 64 * 1024)?;
    gql::decode_single(&NetResponse {
        status: i32::from(receipt.status),
        headers: Default::default(),
        body: receipt.body_utf8.expose_secret().as_bytes().to_vec(),
    })
    .map_err(api19::redact)
}
