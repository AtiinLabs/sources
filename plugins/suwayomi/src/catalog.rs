//! The server's sources as the settings and the search form show them: which are pinned,
//! which languages exist, and the paged option catalogs behind the two multi-selects.

use ito_rs::controls::{ChoiceOption, OptionPage, OptionQuery, OptionRequest};
use serde_json::json;

use crate::dto::{ContentWarning, SourceNode, SourcesData};
use crate::error::{Failure, Result};
use crate::gql::Client;
use crate::host::Host;
use crate::keys::{SourceId, identity_digest};
use crate::queries;
use crate::settings::{CATALOG_LANGUAGES, CATALOG_SOURCES, Config, LOCAL_LANGUAGE};

/// The longest group name an option may have, in bytes (the SDK's limit).
const MAX_GROUP_BYTES: usize = 128;
/// The longest option label, in bytes (the SDK's limit).
const MAX_LABEL_BYTES: usize = 256;

/// Whether the user has chosen to see a source: adult-only sources are hidden by default.
pub fn is_shown(source: &SourceNode, config: &Config) -> bool {
    config.show_nsfw || source.content_warning != ContentWarning::Nsfw
}

/// The document that fetches the pinned sources, or `None` when nothing is pinned.
pub fn pinned_operation(config: &Config) -> Option<queries::Operation> {
    if config.pinned.is_empty() {
        return None;
    }
    let ids: Vec<&str> = config.pinned.iter().map(SourceId::as_str).collect();
    Some(queries::SOURCES_BY_ID.with(json!({ "ids": ids })))
}

/// The pinned sources the server still has and the user may see, in the order they were
/// pinned. A source that was uninstalled is simply absent.
pub fn in_pinned_order(nodes: &[SourceNode], config: &Config) -> Vec<SourceNode> {
    let mut ordered = Vec::with_capacity(nodes.len());
    for id in &config.pinned {
        if let Some(node) = nodes.iter().find(|node| node.id == id.as_str())
            && is_shown(node, config)
        {
            ordered.push(node.clone());
        }
    }
    ordered
}

/// The pinned sources, fetched.
///
/// # Errors
/// Any failure of the request.
pub fn pinned<H: Host>(client: &Client<'_, H>) -> Result<Vec<SourceNode>> {
    let Some(operation) = pinned_operation(client.config()) else {
        return Ok(Vec::new());
    };
    let data: SourcesData = client.run(&operation)?;
    Ok(in_pinned_order(&data.sources.nodes, client.config()))
}

/// What the user sees for a language code. The Local source has no real language.
pub fn language_label(code: &str) -> String {
    let name = match code {
        LOCAL_LANGUAGE => "Local files",
        "all" => "All languages",
        "en" => "English",
        "ja" => "Japanese",
        "ko" => "Korean",
        "zh" => "Chinese",
        "zh-Hans" => "Chinese (Simplified)",
        "zh-Hant" => "Chinese (Traditional)",
        "es" => "Spanish",
        "es-419" => "Spanish (Latin America)",
        "fr" => "French",
        "de" => "German",
        "it" => "Italian",
        "pt" => "Portuguese",
        "pt-BR" => "Portuguese (Brazil)",
        "ru" => "Russian",
        "ar" => "Arabic",
        "id" => "Indonesian",
        "th" => "Thai",
        "vi" => "Vietnamese",
        "tr" => "Turkish",
        "pl" => "Polish",
        "nl" => "Dutch",
        "hi" => "Hindi",
        "uk" => "Ukrainian",
        _ => return code.to_owned(),
    };
    name.to_owned()
}

fn source_option(source: &SourceNode) -> ChoiceOption {
    let label = crate::mapping::truncate(source.display_name.trim(), MAX_LABEL_BYTES);
    let label = if label.is_empty() {
        source.id.as_str()
    } else {
        label
    };
    let option = ChoiceOption::new(source.id.clone(), label);
    match source
        .extension
        .as_ref()
        .map(|extension| extension.name.trim())
        .filter(|name| !name.is_empty())
    {
        Some(group) => option.grouped(crate::mapping::truncate(group, MAX_GROUP_BYTES)),
        None => option,
    }
}

fn revision(values: &[String]) -> String {
    let parts: Vec<&str> = values.iter().map(String::as_str).collect();
    identity_digest(&parts)
}

/// One page of a catalog, or the labels of selected values.
///
/// # Errors
/// [`Failure::NotConfigured`] without a server, any failure of the requests, and
/// [`Failure::InvalidLink`] for a catalog the plugin did not declare.
pub fn option_page<H: Host>(host: &H, request: &OptionRequest) -> Result<OptionPage> {
    let client = Client::connect(host)?;
    match request.catalog.as_str() {
        CATALOG_LANGUAGES => languages(&client, request),
        CATALOG_SOURCES => sources(&client, request),
        _ => Err(Failure::InvalidLink),
    }
}

fn languages<H: Host>(client: &Client<'_, H>, request: &OptionRequest) -> Result<OptionPage> {
    let data: SourcesData = client.run(&queries::SOURCES_ALL.with(json!({})))?;
    let mut codes: Vec<String> = Vec::new();
    for source in &data.sources.nodes {
        if !codes.contains(&source.lang) {
            codes.push(source.lang.clone());
        }
    }
    codes.sort_by_cached_key(|code| (code != "all", language_label(code).to_lowercase()));
    let all: Vec<ChoiceOption> = codes
        .iter()
        .map(|code| ChoiceOption::new(code.clone(), language_label(code)))
        .collect();
    Ok(page_of(all, request, |option, text| {
        option.label.to_lowercase().contains(text) || option.value.to_lowercase().contains(text)
    }))
}

fn sources<H: Host>(client: &Client<'_, H>, request: &OptionRequest) -> Result<OptionPage> {
    match &request.query {
        OptionQuery::Values(ids) => {
            let data: SourcesData =
                client.run(&queries::SOURCES_BY_ID.with(json!({ "ids": ids })))?;
            let options = ids
                .iter()
                .map(
                    |id| match data.sources.nodes.iter().find(|node| &node.id == id) {
                        Some(source) => source_option(source),
                        // A source that is gone keeps its id as its label, so it can be unpinned.
                        None => ChoiceOption::new(id.clone(), id.clone()),
                    },
                )
                .collect();
            Ok(OptionPage {
                options,
                next_offset: None,
                total: None,
                revision: None,
            })
        }
        OptionQuery::Search { .. } => {
            let operation =
                queries::SOURCES_BY_LANGUAGE.with(json!({ "langs": client.config().languages }));
            let data: SourcesData = client.run(&operation)?;
            let shown: Vec<ChoiceOption> = data
                .sources
                .nodes
                .iter()
                .filter(|source| is_shown(source, client.config()))
                .map(source_option)
                .collect();
            Ok(page_of(shown, request, |option, text| {
                option.label.to_lowercase().contains(text)
            }))
        }
    }
}

/// The page of `options` a search request asks for, after filtering by its text.
fn page_of(
    options: Vec<ChoiceOption>,
    request: &OptionRequest,
    matches: impl Fn(&ChoiceOption, &str) -> bool,
) -> OptionPage {
    match &request.query {
        OptionQuery::Values(wanted) => OptionPage {
            options: wanted
                .iter()
                .map(|value| {
                    options
                        .iter()
                        .find(|option| &option.value == value)
                        .cloned()
                        .unwrap_or_else(|| ChoiceOption::new(value.clone(), language_label(value)))
                })
                .collect(),
            next_offset: None,
            total: None,
            revision: None,
        },
        OptionQuery::Search { text, offset } => {
            let text = text.trim().to_lowercase();
            let found: Vec<ChoiceOption> = options
                .into_iter()
                .filter(|option| text.is_empty() || matches(option, &text))
                .collect();
            let values: Vec<String> = found.iter().map(|option| option.value.clone()).collect();
            let total = found.len();
            let start = usize::try_from(*offset).unwrap_or(usize::MAX).min(total);
            let end = start.saturating_add(request.limit as usize).min(total);
            OptionPage {
                options: found[start..end].to_vec(),
                next_offset: (end < total).then(|| u32::try_from(end).unwrap_or(u32::MAX)),
                total: u32::try_from(total).ok(),
                revision: Some(revision(&values)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeHost, fixtures};
    use ito_rs::controls::validate_page;

    fn search(catalog: &str, text: &str, offset: u32, limit: u32) -> OptionRequest {
        OptionRequest {
            catalog: catalog.to_owned(),
            query: OptionQuery::Search {
                text: text.to_owned(),
                offset,
            },
            limit,
        }
    }

    fn values(catalog: &str, ids: &[&str]) -> OptionRequest {
        OptionRequest {
            catalog: catalog.to_owned(),
            query: OptionQuery::Values(ids.iter().map(|id| (*id).to_owned()).collect()),
            limit: u32::try_from(ids.len()).unwrap(),
        }
    }

    #[test]
    fn languages_are_listed_once_with_labels_and_all_first() {
        let host = FakeHost::configured().graphql(&["query SourcesAll"], fixtures::SOURCES_ALL);
        let request = search("languages", "", 0, 100);
        let page = option_page(&host, &request).unwrap();
        validate_page(&page, &request).expect("the SDK accepts the page");
        assert_eq!(page.options[0].value, "all");
        let english = page.options.iter().find(|o| o.value == "en").unwrap();
        assert_eq!(english.label, "English");
        let local = page
            .options
            .iter()
            .find(|o| o.value == "localsourcelang")
            .unwrap();
        assert_eq!(local.label, "Local files");
        let mut seen = std::collections::HashSet::new();
        assert!(
            page.options.iter().all(|o| seen.insert(&o.value)),
            "no duplicate codes"
        );
        assert!(
            page.options.len() > 30,
            "MangaDex alone has dozens of languages"
        );
    }

    #[test]
    fn languages_page_by_offset_and_search_by_label_or_code() {
        let host = FakeHost::configured().graphql(&["query SourcesAll"], fixtures::SOURCES_ALL);
        let first = option_page(&host, &search("languages", "", 0, 5)).unwrap();
        assert_eq!(first.options.len(), 5);
        assert_eq!(first.next_offset, Some(5));
        let second = option_page(&host, &search("languages", "", 5, 5)).unwrap();
        assert_ne!(first.options[0], second.options[0]);
        let found = option_page(&host, &search("languages", "portu", 0, 100)).unwrap();
        let values: Vec<&str> = found.options.iter().map(|o| o.value.as_str()).collect();
        assert!(
            values.contains(&"pt-BR") && values.contains(&"pt"),
            "{values:?}"
        );
        assert_eq!(found.next_offset, None);
        let by_code = option_page(&host, &search("languages", "es-419", 0, 100)).unwrap();
        assert_eq!(by_code.options[0].value, "es-419");
    }

    #[test]
    fn sources_are_listed_by_display_name_grouped_by_extension() {
        let host = FakeHost::configured().graphql(&["query SourcesByLanguage"], fixtures::SOURCES);
        let request = search("sources", "", 0, 100);
        let page = option_page(&host, &request).unwrap();
        validate_page(&page, &request).unwrap();
        let labels: Vec<&str> = page.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Local source", "MangaDex (EN)", "MangaDex (ALL)"]);
        assert_eq!(page.options[1].value, "2499283573021220255");
        assert_eq!(page.options[1].group.as_deref(), Some("MangaDex"));
        let request = &host.graphql_bodies()[0];
        assert_eq!(
            request["variables"]["langs"],
            serde_json::json!(["en", "all", "localsourcelang"])
        );
    }

    #[test]
    fn adult_only_sources_are_hidden_unless_chosen() {
        let adult = fixtures::SOURCES.replacen("\"MIXED\"", "\"NSFW\"", 1);
        let hidden = FakeHost::configured().graphql(&["query SourcesByLanguage"], &adult);
        let labels = |host: &FakeHost| -> Vec<String> {
            option_page(host, &search("sources", "", 0, 100))
                .unwrap()
                .options
                .into_iter()
                .map(|o| o.label)
                .collect()
        };
        assert_eq!(labels(&hidden), ["Local source", "MangaDex (ALL)"]);
        let shown = FakeHost::configured()
            .setting("show_nsfw", "true")
            .graphql(&["query SourcesByLanguage"], &adult);
        assert_eq!(labels(&shown).len(), 3);
    }

    #[test]
    fn source_search_is_a_case_insensitive_substring_of_the_name() {
        let host = FakeHost::configured().graphql(&["query SourcesByLanguage"], fixtures::SOURCES);
        let page = option_page(&host, &search("sources", "mangadex (e", 0, 100)).unwrap();
        assert_eq!(page.options.len(), 1);
        assert_eq!(page.options[0].label, "MangaDex (EN)");
        assert_eq!(page.total, Some(1));
    }

    #[test]
    fn selected_ids_resolve_to_labels_and_unknown_ids_keep_their_id() {
        let host = FakeHost::configured().graphql(&["query SourcesById"], fixtures::SOURCES);
        let request = values("sources", &["2499283573021220255", "424242"]);
        let page = option_page(&host, &request).unwrap();
        validate_page(&page, &request).unwrap();
        assert_eq!(page.options[0].label, "MangaDex (EN)");
        assert_eq!(page.options[1].label, "424242");
        assert_eq!(page.next_offset, None);
    }

    #[test]
    fn selected_language_codes_resolve_without_asking_twice() {
        let host = FakeHost::configured().graphql(&["query SourcesAll"], fixtures::SOURCES_ALL);
        let request = values("languages", &["pt-BR", "xx"]);
        let page = option_page(&host, &request).unwrap();
        validate_page(&page, &request).unwrap();
        assert_eq!(page.options[0].label, "Portuguese (Brazil)");
        assert_eq!(page.options[1].label, "xx");
    }

    #[test]
    fn an_unknown_catalog_is_refused() {
        let host = FakeHost::configured();
        assert!(matches!(
            option_page(&host, &search("nope", "", 0, 10)),
            Err(Failure::InvalidLink)
        ));
        assert!(host.requests().is_empty());
    }

    #[test]
    fn the_pinned_sources_keep_the_order_they_were_pinned_in() {
        let host = FakeHost::configured()
            .setting("pinned_sources", r#"["6404943692147160087","0","999"]"#);
        let config = Config::load(&host).unwrap();
        let data: SourcesData = serde_json::from_value(
            serde_json::from_str::<serde_json::Value>(fixtures::SOURCES).unwrap()["data"].clone(),
        )
        .unwrap();
        let ordered = in_pinned_order(&data.sources.nodes, &config);
        let names: Vec<&str> = ordered.iter().map(|s| s.display_name.as_str()).collect();
        assert_eq!(
            names,
            ["MangaDex (ALL)", "Local source"],
            "an uninstalled source is skipped"
        );
    }
}
