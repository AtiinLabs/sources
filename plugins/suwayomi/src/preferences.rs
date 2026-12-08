//! Source preference edits resolve key and type to a fresh position on every invocation.

use ito_rs::actions::{
    ActionDescriptor, ActionInput, ActionRequest, ActionResult, CredentialKind, InputValue,
};
use ito_rs::pages::Row;
use serde_json::{Value, json};

use crate::actions;
use crate::api19;
use crate::error::{Failure, Result};
use crate::gql::Client;
use crate::host::Host;
use crate::keys::{self, SourceId};
use crate::management;

const PREFERENCES: &str = "query PlatformPreferences($id:LongString!){source(id:$id){id preferences{__typename ... on CheckBoxPreference{key title enabled visible boolValue:currentValue boolDefault:default} ... on SwitchPreference{key title enabled visible boolValue:currentValue boolDefault:default} ... on EditTextPreference{key title enabled visible textValue:currentValue} ... on ListPreference{key title enabled visible listValue:currentValue listDefault:default entries entryValues} ... on MultiSelectListPreference{key title enabled visible multiValue:currentValue multiDefault:default entries entryValues}}}}";
const UPDATE: &str = "mutation PlatformPreference($input:UpdateSourcePreferenceInput!){updateSourcePreference(input:$input){source{id}}}";

pub struct Preference {
    position: usize,
    kind: String,
    key: String,
    title: String,
    enabled: bool,
    visible: bool,
    raw: Value,
}

impl Preference {
    fn id(&self) -> String {
        format!("pref.{}", keys::identity_digest(&[&self.key, &self.kind]))
    }

    fn input(&self) -> Result<Option<ActionInput>> {
        let id = "value".to_owned();
        let title = "Replacement value".to_owned();
        Ok(match self.kind.as_str() {
            "EditTextPreference" => Some(ActionInput::Secret {
                id,
                title,
                kind: CredentialKind::Token,
                required: false,
            }),
            "SwitchPreference" | "CheckBoxPreference" => Some(ActionInput::Toggle {
                id,
                title,
                default: self.raw["boolValue"]
                    .as_bool()
                    .or(self.raw["boolDefault"].as_bool())
                    .ok_or(Failure::Unreadable)?,
            }),
            "ListPreference" => {
                let options = self.options()?;
                let default = self.raw["listValue"]
                    .as_str()
                    .or(self.raw["listDefault"].as_str())
                    .filter(|v| options.iter().any(|o| o.value == *v))
                    .map(str::to_owned);
                Some(ActionInput::Choice {
                    id,
                    title,
                    options,
                    default,
                })
            }
            "MultiSelectListPreference" => {
                let options = self.options()?;
                let selected = self
                    .raw
                    .get("multiValue")
                    .filter(|v| !v.is_null())
                    .or_else(|| self.raw.get("multiDefault"))
                    .filter(|v| !v.is_null());
                let default = selected
                    .map(|v| api19::decode::<Vec<String>>(v.clone()))
                    .transpose()?
                    .unwrap_or_default();
                api19::require(
                    default
                        .iter()
                        .all(|v| options.iter().any(|o| &o.value == v)),
                )?;
                Some(ActionInput::MultiSelect {
                    id,
                    title,
                    options,
                    default,
                })
            }
            _ => None,
        })
    }

    fn options(&self) -> Result<Vec<ito_rs::actions::ChoiceOption>> {
        let entries = api19::array(&self.raw, "entries")?;
        let values = api19::array(&self.raw, "entryValues")?;
        api19::require(entries.len() == values.len() && values.len() <= 256)?;
        entries
            .iter()
            .zip(values)
            .map(|(label, value)| {
                Ok(ito_rs::actions::ChoiceOption {
                    label: label.as_str().ok_or(Failure::Unreadable)?.to_owned(),
                    value: value.as_str().ok_or(Failure::Unreadable)?.to_owned(),
                })
            })
            .collect()
    }

    pub fn descriptor(&self) -> Result<ActionDescriptor> {
        let mut action = actions::descriptor("preference.edit", "Edit preference");
        if let Some(input) = self.input()? {
            action.inputs.push(input);
        } else {
            action.enabled = false;
            action.disabled_reason =
                Some("This server preference type has no supported editor.".into());
        }
        if !self.enabled {
            action.enabled = false;
            action.disabled_reason = Some("The server disabled this preference.".into());
        }
        Ok(action)
    }

    pub fn row(&self) -> Result<Option<Row>> {
        if !self.visible {
            return Ok(None);
        }
        let mut row = management::row(&self.id(), &self.title);
        // Text values may be credentials even when their key/name looks harmless.
        row.subtitle = Some(
            match self.kind.as_str() {
                "EditTextPreference" => {
                    if self.raw["textValue"].is_null() {
                        "No stored value reported"
                    } else {
                        "Configured value is hidden"
                    }
                }
                "SwitchPreference" | "CheckBoxPreference" => {
                    match self.raw["boolValue"].as_bool() {
                        Some(true) => "On",
                        Some(false) => "Off",
                        None => "Server value unknown",
                    }
                }
                "ListPreference" => "Single selection",
                "MultiSelectListPreference" => "Multiple selections",
                _ => "Unsupported preference type",
            }
            .into(),
        );
        row.actions.push(self.descriptor()?);
        Ok(Some(row))
    }
}

pub fn read<H: Host>(client: &Client<'_, H>, source: &str) -> Result<Vec<Preference>> {
    SourceId::parse(source).ok_or(Failure::InvalidLink)?;
    let data = api19::query(client, PREFERENCES, json!({"id":source}))?;
    let node = api19::object(&data, "source")?;
    api19::require(api19::text(node, "id")? == source)?;
    let mut result = Vec::new();
    let mut keys = std::collections::BTreeSet::new();
    for (position, raw) in api19::array(node, "preferences")?.iter().enumerate() {
        let kind = api19::text(raw, "__typename")?.to_owned();
        let Some(key) = raw.get("key").and_then(Value::as_str) else {
            continue;
        };
        api19::require(keys.insert((key.to_owned(), kind.clone())))?;
        result.push(Preference {
            position,
            kind,
            key: key.into(),
            title: raw["title"]
                .as_str()
                .unwrap_or("Source preference")
                .to_owned(),
            enabled: raw["enabled"].as_bool().unwrap_or(false),
            visible: raw["visible"].as_bool().unwrap_or(false),
            raw: raw.clone(),
        });
    }
    Ok(result)
}

pub fn descriptor<H: Host>(
    client: &Client<'_, H>,
    source: &str,
    row_id: &str,
) -> Result<ActionDescriptor> {
    let prefs = read(client, source)?;
    let mut found = prefs.iter().filter(|p| p.id() == row_id);
    let pref = found.next().ok_or(Failure::InvalidLink)?;
    api19::require(found.next().is_none())?;
    pref.descriptor()
}

pub fn run<H: Host>(
    client: &Client<'_, H>,
    request: &ActionRequest,
    source: &str,
    row_id: &str,
) -> Result<ActionResult> {
    api19::require(request.continuation.is_none() && request.inputs.len() <= 1)?;
    let prefs = read(client, source)?;
    let mut found = prefs.iter().filter(|p| p.id() == row_id);
    let pref = found.next().ok_or(Failure::InvalidLink)?;
    api19::require(found.next().is_none() && pref.enabled && pref.visible)?;
    let Some(value) = request.inputs.get("value") else {
        return Ok(actions::no_change());
    };
    let (field, value) = match (pref.kind.as_str(), value) {
        ("EditTextPreference", InputValue::Secret { value }) => {
            ("editTextState", json!(value.expose_secret()))
        }
        ("SwitchPreference", InputValue::Toggle { value }) => ("switchState", json!(value)),
        ("CheckBoxPreference", InputValue::Toggle { value }) => ("checkBoxState", json!(value)),
        ("ListPreference", InputValue::Choice { value }) => {
            api19::require(pref.options()?.iter().any(|o| &o.value == value))?;
            ("listState", json!(value))
        }
        ("MultiSelectListPreference", InputValue::MultiSelect { values }) => {
            let options = pref.options()?;
            let unique: std::collections::BTreeSet<_> = values.iter().collect();
            api19::require(
                unique.len() == values.len()
                    && values.iter().all(|v| options.iter().any(|o| &o.value == v)),
            )?;
            ("multiSelectState", json!(values))
        }
        _ => return Err(Failure::InvalidLink),
    };
    let current = match field {
        "editTextState" => &pref.raw["textValue"],
        "switchState" | "checkBoxState" => &pref.raw["boolValue"],
        "listState" => &pref.raw["listValue"],
        _ => &pref.raw["multiValue"],
    };
    if current == &value {
        return Ok(actions::no_change());
    }
    let mut change = json!({"position":pref.position});
    change[field] = value.clone();
    let result = api19::mutate(client, UPDATE, json!({"source":source,"change":change}))?;
    api19::require(result["updateSourcePreference"]["source"]["id"].as_str() == Some(source))?;
    let after = read(client, source)?;
    let after = after
        .iter()
        .find(|p| p.key == pref.key && p.kind == pref.kind)
        .ok_or(Failure::Unreadable)?;
    let acknowledged = match field {
        "editTextState" => &after.raw["textValue"],
        "switchState" | "checkBoxState" => &after.raw["boolValue"],
        "listState" => &after.raw["listValue"],
        _ => &after.raw["multiValue"],
    };
    api19::require(acknowledged == &value)?;
    Ok(actions::done())
}
