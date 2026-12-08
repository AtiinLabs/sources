//! Explicit tracker operations, native score options, and locally acknowledged login generations.

use ito_rs::actions::{
    ActionDescriptor, ActionInput, ActionRequest, ActionResult, Confirmation, CredentialKind,
    InputValue,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::actions;
use crate::api19::{self, Connection};
use crate::error::{Failure, Result};
use crate::gql::Client;
use crate::host::Host;

pub const LIMITATION: &str = "Suwayomi does not expose tracker account identity. Drafts require a login acknowledged here and are bound to that explicit login generation and this server account. An account replacement made outside Ito cannot be independently verified; sign in again here before editing after an external account change.";
pub const TRACKERS: &str = "query PlatformTrackers{trackers{totalCount pageInfo{hasNextPage endCursor} nodes{id name isLoggedIn isTokenExpired supportsPrivateTracking supportsReadingDates supportsTrackDeletion scores statuses{name value}}}}";
const TRACKER: &str = "query PlatformTracker($id:Int!){tracker(id:$id){id name isLoggedIn isTokenExpired authUrl supportsPrivateTracking supportsReadingDates supportsTrackDeletion scores statuses{name value}}}";
const RECORDS: &str = "query PlatformTrackRecords($id:Int!){trackRecords(condition:{mangaId:$id},first:257){totalCount pageInfo{hasNextPage endCursor} nodes{id mangaId trackerId remoteId status lastChapterRead score displayScore startDate finishDate private}}}";
const SEARCH: &str = "query PlatformTrackerSearch($input:SearchTrackerInput!){searchTracker(input:$input){trackSearches{remoteId trackerId title status lastChapterRead displayScore}}}";
const CREDENTIALS: &str = "mutation PlatformTrackerCredentials($input:LoginTrackerCredentialsInput!){loginTrackerCredentials(input:$input){isLoggedIn tracker{id isLoggedIn}}}";
const OAUTH: &str = "mutation PlatformTrackerOAuth($input:LoginTrackerOAuthInput!){loginTrackerOAuth(input:$input){isLoggedIn tracker{id isLoggedIn}}}";
const LOGOUT: &str = "mutation PlatformTrackerLogout($input:LogoutTrackerInput!){logoutTracker(input:$input){isLoggedIn tracker{id isLoggedIn}}}";
const BIND: &str = "mutation PlatformTrackerBind($input:BindTrackInput!){bindTrack(input:$input){trackRecord{id mangaId trackerId remoteId status lastChapterRead score displayScore startDate finishDate private}}}";
const REFRESH: &str = "mutation PlatformTrackerRefresh($input:FetchTrackInput!){fetchTrack(input:$input){trackRecord{id mangaId trackerId remoteId status lastChapterRead score displayScore startDate finishDate private}}}";
const EDIT: &str = "mutation PlatformTrackerEdit($input:UpdateTrackInput!){updateTrack(input:$input){trackRecord{id mangaId trackerId remoteId status lastChapterRead score displayScore startDate finishDate private}}}";
const UNBIND: &str = "mutation PlatformTrackerUnbind($input:UnbindTrackInput!){unbindTrack(input:$input){trackRecord{id mangaId trackerId remoteId}}}";

#[derive(Serialize, Deserialize)]
struct LoginGeneration {
    binding: String,
    generation: String,
}

fn generation<H: Host>(client: &Client<'_, H>, tracker: i32) -> Result<Option<String>> {
    let raw = client
        .host()
        .get_setting(&format!("tracker.session.{tracker}"))?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let stored: LoginGeneration = serde_json::from_str(&raw).map_err(|_| Failure::Unreadable)?;
    Ok((stored.binding == client.config().identity()).then_some(stored.generation))
}

fn login_ack<H: Host>(
    client: &Client<'_, H>,
    request: &ActionRequest,
    tracker: i32,
    payload: &Value,
) -> Result<()> {
    api19::require(
        api19::boolean(payload, "isLoggedIn")?
            && api19::int(api19::object(payload, "tracker")?, "id")? == tracker
            && api19::boolean(&payload["tracker"], "isLoggedIn")?,
    )?;
    let invocation = request
        .invocation_id
        .as_deref()
        .ok_or(Failure::InvalidLink)?;
    let value = LoginGeneration {
        binding: client.config().identity(),
        generation: crate::keys::identity_digest(&[invocation, &tracker.to_string()]),
    };
    client.host().set_secret(
        &format!("tracker.session.{tracker}"),
        &serde_json::to_string(&value).map_err(|_| Failure::Unreadable)?,
    );
    // Metadata must be re-read after login, not inherited from logged-out defaults.
    let after = read(client, tracker)?;
    api19::require(
        api19::boolean(&after, "isLoggedIn")? && !api19::boolean(&after, "isTokenExpired")?,
    )
}

pub fn read<H: Host>(client: &Client<'_, H>, tracker: i32) -> Result<Value> {
    let value = api19::query(client, TRACKER, json!({"id":tracker}))?;
    let tracker_value = api19::object(&value, "tracker")?;
    api19::require(api19::int(tracker_value, "id")? == tracker)?;
    Ok(tracker_value.clone())
}

pub fn records<H: Host>(
    client: &Client<'_, H>,
    entry: &ito_rs::sync::EntryRef,
) -> Result<Vec<Value>> {
    let state = api19::manga(client, entry)?;
    let data = api19::query(client, RECORDS, json!({"id":state.id}))?;
    let records: Connection<Value> = api19::field(data, "trackRecords")?;
    api19::complete(&records)?;
    api19::require(records.nodes.len() <= 256)?;
    for record in &records.nodes {
        api19::require(api19::int(record, "mangaId")? == state.id)?;
    }
    Ok(records.nodes)
}

fn secret(id: &str, title: &str, kind: CredentialKind) -> ActionInput {
    ActionInput::Secret {
        id: id.into(),
        title: title.into(),
        kind,
        required: true,
    }
}

pub fn auth_actions(tracker: i32) -> Vec<ActionDescriptor> {
    let mut credentials =
        actions::descriptor("tracker.credentials", "Sign in with tracker credentials");
    credentials.inputs = vec![
        secret("username", "Tracker username", CredentialKind::Username),
        secret("password", "Tracker password", CredentialKind::Password),
    ];
    let mut oauth = actions::descriptor("tracker.oauth", "Complete browser authorization");
    oauth.subtitle=Some("Paste the full callback URL from your existing official Suwayomi browser authorization flow. No token or PIN conversion is performed.".into());
    oauth.inputs = vec![secret(
        "callback",
        "Full authorization callback URL",
        CredentialKind::Token,
    )];
    let mut logout = actions::descriptor("tracker.logout", "Sign out tracker");
    logout.confirm = Some(Confirmation {
        title: "Sign out tracker?".into(),
        message: "This invalidates tracker drafts created for the current explicit login.".into(),
        confirm_label: "Sign out".into(),
    });
    let check = actions::descriptor(
        "tracker.check",
        "Check account status after browser sign-in",
    );
    let mut result = vec![check];
    if matches!(tracker, 3 | 7) {
        result.push(credentials);
    }
    if matches!(tracker, 4 | 5) {
        result.push(oauth);
    }
    result.push(logout);
    result
}

pub fn search<H: Host>(client: &Client<'_, H>, tracker: i32, query: &str) -> Result<Vec<Value>> {
    let current = read(client, tracker)?;
    api19::require(
        api19::boolean(&current, "isLoggedIn")? && !api19::boolean(&current, "isTokenExpired")?,
    )?;
    api19::require(generation(client, tracker)?.is_some())?;
    let data = api19::query(
        client,
        SEARCH,
        json!({"input":{"trackerId":tracker,"query":query}}),
    )?;
    let searches = api19::array(api19::object(&data, "searchTracker")?, "trackSearches")?;
    for found in searches {
        api19::require(api19::int(found, "trackerId")? == tracker)?;
    }
    Ok(searches.to_vec())
}

pub fn bind_descriptor<H: Host>(client: &Client<'_, H>, tracker: i32) -> Result<ActionDescriptor> {
    let mut result = actions::descriptor("tracker.bind", "Bind tracker entry");
    stamp(client, tracker, &mut result)?;
    Ok(result)
}

fn stamp<H: Host>(
    client: &Client<'_, H>,
    tracker: i32,
    descriptor: &mut ActionDescriptor,
) -> Result<()> {
    match generation(client, tracker)? {
        Some(generation) => descriptor.id = format!("{}.{generation}", descriptor.id),
        None => {
            descriptor.enabled = false;
            descriptor.disabled_reason=Some("Sign in to this tracker here first. No verifiable explicit login generation exists for this server account.".into());
        }
    }
    Ok(())
}

pub fn record_actions<H: Host>(
    client: &Client<'_, H>,
    record: &Value,
) -> Result<Vec<ActionDescriptor>> {
    let id = api19::int(record, "trackerId")?;
    let tracker = read(client, id)?;
    let mut edit = actions::descriptor("tracker.edit", "Edit tracker entry");
    let scores = api19::array(&tracker, "scores")?;
    let statuses = api19::array(&tracker, "statuses")?;
    api19::require(scores.len() <= 256 && statuses.len() <= 256)?;
    edit.inputs.push(ActionInput::Choice {
        id: "score".into(),
        title: "Rating (server-native scale)".into(),
        options: scores
            .iter()
            .map(|v| {
                let s = v.as_str().ok_or(Failure::Unreadable)?;
                Ok(ito_rs::actions::ChoiceOption {
                    value: s.into(),
                    label: s.into(),
                })
            })
            .collect::<Result<_>>()?,
        default: None,
    });
    edit.inputs.push(ActionInput::Choice {
        id: "status".into(),
        title: "Status".into(),
        options: statuses
            .iter()
            .map(|v| {
                Ok(ito_rs::actions::ChoiceOption {
                    value: api19::int(v, "value")?.to_string(),
                    label: api19::text(v, "name")?.into(),
                })
            })
            .collect::<Result<_>>()?,
        default: None,
    });
    edit.inputs.push(ActionInput::Number {
        id: "progress".into(),
        title: "Chapters read".into(),
        min: Some(0.0),
        max: None,
        step: None,
        default: None,
    });
    if api19::boolean(&tracker, "supportsReadingDates")? {
        for (id, title) in [
            ("start_date", "Start date (Unix milliseconds)"),
            ("finish_date", "Finish date (Unix milliseconds)"),
        ] {
            edit.inputs.push(ActionInput::Text {
                id: id.into(),
                title: title.into(),
                placeholder: None,
            });
        }
    }
    if api19::boolean(&tracker, "supportsPrivateTracking")? {
        edit.inputs.push(ActionInput::Toggle {
            id: "private".into(),
            title: "Private".into(),
            default: api19::boolean(record, "private")?,
        });
    }
    let mut refresh = actions::descriptor("tracker.refresh", "Refresh tracker entry");
    let mut unbind = actions::descriptor("tracker.unbind", "Unbind tracker entry");
    unbind.confirm = Some(Confirmation {
        title: "Unbind tracker entry?".into(),
        message: "This removes the server link, without deleting the provider's entry.".into(),
        confirm_label: "Unbind".into(),
    });
    for action in [&mut edit, &mut refresh, &mut unbind] {
        stamp(client, id, action)?;
        if !api19::boolean(&tracker, "isLoggedIn")? || api19::boolean(&tracker, "isTokenExpired")? {
            action.enabled = false;
            action.disabled_reason = Some("Tracker login is unavailable or expired.".into());
        }
    }
    Ok(vec![edit, refresh, unbind])
}

pub fn run<H: Host>(
    client: &Client<'_, H>,
    request: &ActionRequest,
    params: &std::collections::BTreeMap<String, String>,
    row: Option<&str>,
) -> Result<ActionResult> {
    api19::require(request.continuation.is_none())?;
    let tracker = params
        .get("tracker")
        .map(|v| api19::decimal(v))
        .transpose()?;
    match request.action_id.as_str() {
        "tracker.credentials" | "tracker.oauth" | "tracker.logout" | "tracker.check" => {
            let tracker = tracker
                .or_else(|| row.and_then(|v| v.parse().ok()))
                .ok_or(Failure::InvalidLink)?;
            let current = read(client, tracker)?;
            if request.action_id == "tracker.check" {
                api19::require(request.inputs.is_empty())?;
                api19::require(
                    api19::boolean(&current, "isLoggedIn")?
                        && !api19::boolean(&current, "isTokenExpired")?,
                )?;
                // Acknowledges only the server's login report, never an invented account id.
                login_ack(
                    client,
                    request,
                    tracker,
                    &json!({"isLoggedIn":true,"tracker":current}),
                )?;
                let mut result = actions::done();
                result.message=Some("The server reports this tracker signed in. It does not expose the tracker account identity; sign in again and check here after any external account change.".into());
                return Ok(result);
            }
            // Invalidate drafts before dispatch, including unknown login/logout outcomes.
            client
                .host()
                .remove_secret(&format!("tracker.session.{tracker}"));
            if request.action_id == "tracker.logout" {
                api19::require(request.confirmed && request.inputs.is_empty())?;
                if !api19::boolean(&current, "isLoggedIn")? {
                    return Ok(actions::no_change());
                }
                let data = api19::mutate(client, LOGOUT, json!({"trackerId":tracker}))?;
                let payload = api19::object(&data, "logoutTracker")?;
                api19::require(
                    !api19::boolean(payload, "isLoggedIn")?
                        && api19::int(api19::object(payload, "tracker")?, "id")? == tracker
                        && !api19::boolean(&payload["tracker"], "isLoggedIn")?,
                )?;
                return Ok(actions::done());
            }
            if request.action_id == "tracker.credentials" {
                api19::require(request.inputs.len() == 2)?;
                let username = actions::secret_input(request, "username")?;
                let password = actions::secret_input(request, "password")?;
                let data = api19::mutate(
                    client,
                    CREDENTIALS,
                    json!({"trackerId":tracker,"username":username,"password":password}),
                )?;
                login_ack(
                    client,
                    request,
                    tracker,
                    api19::object(&data, "loginTrackerCredentials")?,
                )?;
            } else {
                api19::require(request.inputs.len() == 1 && matches!(tracker, 4 | 5))?;
                let callback = actions::secret_input(request, "callback")?;
                validate_callback(callback)?;
                // The original URL is passed unchanged; no state/PKCE/PIN invention.
                let data = api19::mutate(
                    client,
                    OAUTH,
                    json!({"trackerId":tracker,"callbackUrl":callback}),
                )?;
                login_ack(
                    client,
                    request,
                    tracker,
                    api19::object(&data, "loginTrackerOAuth")?,
                )?;
            }
            Ok(actions::done())
        }
        _ => {
            let (action, draft_generation) = request
                .action_id
                .rsplit_once('.')
                .ok_or(Failure::InvalidLink)?;
            let entry = actions::entry_from_params(params)?;
            let state = api19::manga(client, &entry)?;
            if action == "tracker.bind" {
                let tracker = tracker.ok_or(Failure::InvalidLink)?;
                check_generation(client, tracker, draft_generation)?;
                let remote = row.ok_or(Failure::InvalidLink)?;
                api19::require(
                    remote.len() <= 20
                        && remote.bytes().all(|b| b.is_ascii_digit())
                        && request.inputs.is_empty(),
                )?;
                let existing = records(client, &entry)?;
                if let Some(existing) = existing
                    .iter()
                    .find(|r| api19::int(r, "trackerId").ok() == Some(tracker))
                {
                    api19::require(api19::text(existing, "remoteId")? == remote)?;
                    return Ok(actions::no_change());
                }
                // Bind only an item still present in a fresh authenticated search result.
                let query = params.get("query").ok_or(Failure::InvalidLink)?;
                let found = search(client, tracker, query)?;
                api19::require(found.iter().any(|r| r["remoteId"].as_str() == Some(remote)))?;
                check_generation(client, tracker, draft_generation)?;
                let data = api19::mutate(
                    client,
                    BIND,
                    json!({"mangaId":state.id,"trackerId":tracker,"remoteId":remote}),
                )?;
                let record = api19::object(api19::object(&data, "bindTrack")?, "trackRecord")?;
                api19::require(
                    api19::int(record, "mangaId")? == state.id
                        && api19::int(record, "trackerId")? == tracker
                        && api19::text(record, "remoteId")? == remote,
                )?;
                return Ok(actions::done());
            }
            let record_id = api19::decimal(row.ok_or(Failure::InvalidLink)?)?;
            let existing = records(client, &entry)?;
            let record = existing
                .iter()
                .find(|r| api19::int(r, "id").ok() == Some(record_id))
                .ok_or(Failure::InvalidLink)?;
            let tracker = api19::int(record, "trackerId")?;
            check_generation(client, tracker, draft_generation)?;
            let metadata = read(client, tracker)?;
            let mut input = json!({"recordId":record_id});
            let (document, field) = match action {
                "tracker.refresh" => {
                    api19::require(request.inputs.is_empty())?;
                    (REFRESH, "fetchTrack")
                }
                "tracker.unbind" => {
                    api19::require(request.confirmed && request.inputs.is_empty())?;
                    input["deleteRemoteTrack"] = json!(false);
                    (UNBIND, "unbindTrack")
                }
                "tracker.edit" => {
                    for (key, value) in &request.inputs {
                        match (key.as_str(), value) {
                            ("score", InputValue::Choice { value }) => {
                                api19::require(
                                    api19::array(&metadata, "scores")?
                                        .iter()
                                        .any(|s| s.as_str() == Some(value)),
                                )?;
                                if record["displayScore"].as_str() != Some(value) {
                                    input["scoreString"] = json!(value);
                                }
                            }
                            ("status", InputValue::Choice { value }) => {
                                let status = api19::decimal(value)?;
                                api19::require(
                                    api19::array(&metadata, "statuses")?
                                        .iter()
                                        .any(|s| s["value"].as_i64() == Some(i64::from(status))),
                                )?;
                                if api19::int(record, "status")? != status {
                                    input["status"] = json!(status);
                                }
                            }
                            ("progress", InputValue::Number { value }) => {
                                api19::require(value.is_finite() && *value >= 0.0)?;
                                if record["lastChapterRead"].as_f64() != Some(*value) {
                                    input["lastChapterRead"] = json!(value);
                                }
                            }
                            ("start_date" | "finish_date", InputValue::Text { value }) => {
                                api19::require(api19::boolean(&metadata, "supportsReadingDates")?)?;
                                let millis: i64 =
                                    value.parse().map_err(|_| Failure::InvalidLink)?;
                                api19::require(millis >= 0)?;
                                let field = if key == "start_date" {
                                    "startDate"
                                } else {
                                    "finishDate"
                                };
                                if record[field].as_str() != Some(value) {
                                    input[field] = json!(value);
                                }
                            }
                            ("private", InputValue::Toggle { value }) => {
                                api19::require(api19::boolean(
                                    &metadata,
                                    "supportsPrivateTracking",
                                )?)?;
                                if api19::boolean(record, "private")? != *value {
                                    input["private"] = json!(value);
                                }
                            }
                            _ => return Err(Failure::InvalidLink),
                        }
                    }
                    if input.as_object().is_some_and(|o| o.len() == 1) {
                        return Ok(actions::no_change());
                    }
                    // Unknown statuses and explicit progress decreases without a selected
                    // rereading state are unsafe. Server statuses are not standardized.
                    let current_status = api19::int(record, "status")?;
                    api19::require(
                        api19::array(&metadata, "statuses")?
                            .iter()
                            .any(|s| s["value"].as_i64() == Some(i64::from(current_status))),
                    )?;
                    if input["lastChapterRead"]
                        .as_f64()
                        .zip(record["lastChapterRead"].as_f64())
                        .is_some_and(|(next, old)| next < old)
                    {
                        let status = match request.inputs.get("status") {
                            Some(InputValue::Choice { value }) => i64::from(api19::decimal(value)?),
                            _ => {
                                return Err(Failure::NotApplied(
                                    "A progress decrease requires an explicit server-supported rereading status.",
                                ));
                            }
                        };
                        api19::require(api19::array(&metadata, "statuses")?.iter().any(|s| {
                            s["value"].as_i64() == Some(status)
                                && s["name"]
                                    .as_str()
                                    .is_some_and(|name| name.eq_ignore_ascii_case("rereading"))
                        }))?;
                    }
                    (EDIT, "updateTrack")
                }
                _ => return Err(Failure::InvalidLink),
            };
            check_generation(client, tracker, draft_generation)?;
            let data = api19::mutate(client, document, input.clone())?;
            let acknowledged = api19::object(api19::object(&data, field)?, "trackRecord")?;
            api19::require(
                api19::int(acknowledged, "id")? == record_id
                    && api19::int(acknowledged, "mangaId")? == state.id
                    && api19::int(acknowledged, "trackerId")? == tracker
                    && api19::text(acknowledged, "remoteId")? == api19::text(record, "remoteId")?,
            )?;
            if action == "tracker.edit" {
                for (key, value) in input.as_object().ok_or(Failure::Unreadable)? {
                    if key == "recordId" {
                        continue;
                    }
                    let key = if key == "scoreString" {
                        "displayScore"
                    } else {
                        key
                    };
                    api19::require(acknowledged.get(key) == Some(value))?;
                }
            }
            check_generation(client, tracker, draft_generation)?;
            if action == "tracker.unbind" {
                api19::require(
                    !records(client, &entry)?
                        .iter()
                        .any(|r| r["id"].as_i64() == Some(i64::from(record_id))),
                )?;
            }
            Ok(actions::done())
        }
    }
}

fn check_generation<H: Host>(client: &Client<'_, H>, tracker: i32, expected: &str) -> Result<()> {
    api19::require(generation(client, tracker)?.as_deref() == Some(expected))?;
    let current = read(client, tracker)?;
    api19::require(
        api19::boolean(&current, "isLoggedIn")? && !api19::boolean(&current, "isTokenExpired")?,
    )
}

fn validate_callback(callback: &str) -> Result<()> {
    api19::require(callback.len() <= 16 * 1024 && !callback.chars().any(char::is_control))?;
    let rest = callback
        .strip_prefix("https://suwayomi.org/tracker-oauth")
        .ok_or(Failure::InvalidLink)?;
    api19::require(rest.starts_with('?') || rest.starts_with('#'))?;
    // No server-supplied state exists. This is an explicit paste from an official flow,
    // not an automatically correlated native OAuth session.
    Ok(())
}
