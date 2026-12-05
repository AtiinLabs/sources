//! Search: the form Ito shows, and the three places it can search.
//!
//! - `library`: the server library, with category, status and genre.
//! - `s:<id>`: one pinned source, with that source's own filters.
//! - `global`: every pinned source at once, merged round-robin.
//!
//! The server has no cross-source search, so global search asks each source and merges.

use std::collections::{HashMap, HashSet};

use ito_rs::controls::{
    ChoiceOption, Control, ControlKind, ControlSection, ControlValue, MultiSelectControl,
    OptionSource, SearchCapabilities, SearchSuggestion, SelectControl, TextControl, ToggleControl,
};
use ito_rs::models::manga::{Manga, PageResult};
use ito_rs::models::{FilterItem, FilterValue};
use serde_json::{Value, json};

use crate::catalog::{in_pinned_order, pinned, pinned_operation};
use crate::dto::{
    BrowseData, CategoriesData, FiltersData, LibraryData, MangaNode, SourceNode, SourcesData,
};
use crate::error::{Failure, Result};
use crate::filters::{FilterForm, SCOPE, control_prefix, scope_value};
use crate::gql::{Client, data_of};
use crate::host::Host;
use crate::keys::SourceId;
use crate::mapping;
use crate::queries::{self, Operation};
use crate::settings::MAX_PINNED;

/// Titles per library page.
pub const LIBRARY_PAGE: usize = 30;
/// Sources asked in one JSON-array POST.
pub const BATCH_SIZE: usize = 4;
/// Controls the form may hold before per-source filters stop being added, below the SDK's
/// 256: the scope, the sort and the library's controls come first.
const CONTROL_BUDGET: usize = 240;
/// Inline options the form may hold, below the SDK's 2048.
const OPTION_BUDGET: usize = 1800;
/// The most bytes the encoded form may take: the SDK's own limit.
const BYTE_BUDGET: usize = ito_rs::controls::limits::CAPABILITIES_BYTES;
/// Suggestions the plugin asks for, and the most it returns.
const SUGGESTION_LIMIT: usize = 20;
/// Queries shorter than this get no suggestions.
const SUGGESTION_MIN_CHARS: usize = 2;
/// The longest suggestion, in bytes (the SDK's limit).
const SUGGESTION_MAX_BYTES: usize = 256;
/// The most categories offered as a filter.
const MAX_CATEGORIES: usize = 200;

pub const GLOBAL: &str = "global";
pub const LIBRARY: &str = "library";
pub const SORT: &str = "sort";
pub const LIB_CATEGORY: &str = "lib.category";
pub const LIB_STATUS: &str = "lib.status";
pub const LIB_GENRE: &str = "lib.genre";

/// How the library is ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibrarySort {
    AddedNewest,
    AddedOldest,
    TitleAscending,
    TitleDescending,
    FetchedNewest,
}

impl LibrarySort {
    const ALL: [(LibrarySort, &'static str, &'static str); 5] = [
        (LibrarySort::AddedNewest, "added_desc", "Recently added"),
        (LibrarySort::AddedOldest, "added_asc", "Oldest added"),
        (LibrarySort::TitleAscending, "title_asc", "Title A–Z"),
        (LibrarySort::TitleDescending, "title_desc", "Title Z–A"),
        (
            LibrarySort::FetchedNewest,
            "fetched_desc",
            "Recently updated",
        ),
    ];

    fn id(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(sort, _, _)| *sort == self)
            .map_or("added_desc", |(_, id, _)| id)
    }

    fn from_id(id: &str) -> Self {
        Self::ALL
            .iter()
            .find(|(_, known, _)| *known == id)
            .map_or(LibrarySort::AddedNewest, |(sort, _, _)| *sort)
    }

    /// The server's `order` list.
    fn order(self) -> Value {
        match self {
            LibrarySort::AddedNewest => {
                json!([{ "by": "IN_LIBRARY_AT", "byType": "DESC" }, { "by": "TITLE" }])
            }
            LibrarySort::AddedOldest => {
                json!([{ "by": "IN_LIBRARY_AT", "byType": "ASC" }, { "by": "TITLE" }])
            }
            LibrarySort::TitleAscending => json!([{ "by": "TITLE" }]),
            LibrarySort::TitleDescending => json!([{ "by": "TITLE", "byType": "DESC" }]),
            LibrarySort::FetchedNewest => {
                json!([{ "by": "LAST_FETCHED_AT", "byType": "DESC" }, { "by": "TITLE" }])
            }
        }
    }
}

/// Which library titles a listing or a search shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LibraryFilter {
    pub category: Category,
    pub title: Option<String>,
    pub statuses: Vec<String>,
    pub genre: Option<String>,
}

/// A library category filter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Category {
    #[default]
    Any,
    /// Titles in no category.
    None,
    One(i32),
}

impl LibraryFilter {
    /// The server's `filter` object.
    fn to_json(&self) -> Value {
        let mut filter = json!({ "inLibrary": { "equalTo": true } });
        match self.category {
            Category::Any => {}
            Category::None => filter["categoryId"] = json!({ "isNull": true }),
            Category::One(id) => filter["categoryId"] = json!({ "equalTo": id }),
        }
        if let Some(title) = &self.title {
            filter["title"] = json!({ "includesInsensitive": title });
        }
        if !self.statuses.is_empty() {
            filter["status"] = json!({ "in": self.statuses });
        }
        if let Some(genre) = &self.genre {
            filter["genre"] = json!({ "includesInsensitive": genre });
        }
        filter
    }
}

/// A page of the library.
///
/// # Errors
/// Any failure of the request.
pub fn library_page<H: Host>(
    client: &Client<'_, H>,
    filter: &LibraryFilter,
    sort: LibrarySort,
    page: i32,
) -> Result<PageResult> {
    let offset = page_offset(page, LIBRARY_PAGE);
    let data: LibraryData = client.run(&queries::LIBRARY.with(json!({
        "filter": filter.to_json(),
        "order": sort.order(),
        "first": LIBRARY_PAGE,
        "offset": offset,
    })))?;
    let shown = offset + data.mangas.nodes.len();
    Ok(PageResult {
        has_next_page: i64::try_from(shown).is_ok_and(|shown| shown < data.mangas.total_count),
        entries: data.mangas.nodes.iter().map(mapping::card).collect(),
    })
}

/// The offset of a 1-based page.
pub fn page_offset(page: i32, size: usize) -> usize {
    usize::try_from(page.max(1) - 1).unwrap_or(0) * size
}

/// What a source listing asks a source for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowseKind {
    Popular,
    Latest,
    Search,
}

impl BrowseKind {
    /// The name the server takes in `FetchSourceMangaInput.type`.
    fn wire(self) -> &'static str {
        match self {
            BrowseKind::Popular => "POPULAR",
            BrowseKind::Latest => "LATEST",
            BrowseKind::Search => "SEARCH",
        }
    }
}

/// The variables of a source listing.
fn browse_input(
    source: &str,
    kind: BrowseKind,
    page: i32,
    query: Option<&str>,
    filters: &[Value],
) -> Value {
    let mut input = json!({ "source": source, "type": kind.wire(), "page": page.max(1) });
    if let Some(query) = query.filter(|query| !query.is_empty()) {
        input["query"] = json!(query);
    }
    if !filters.is_empty() {
        input["filters"] = json!(filters);
    }
    json!({ "input": input })
}

/// One page of a source: its popular or latest titles, or a search of it.
///
/// # Errors
/// Any failure of the request; a source that is not installed is [`Failure::SourceGone`].
pub fn browse<H: Host>(
    client: &Client<'_, H>,
    source: &SourceId,
    kind: BrowseKind,
    page: i32,
    query: Option<&str>,
    filters: &[Value],
) -> Result<PageResult> {
    let data: BrowseData = client.run(&queries::BROWSE.with(browse_input(
        source.as_str(),
        kind,
        page,
        query,
        filters,
    )))?;
    Ok(PageResult {
        entries: data.page.mangas.iter().map(mapping::card).collect(),
        has_next_page: data.page.has_next_page,
    })
}

// ---- the search form ----------------------------------------------------------------------

fn inline(options: &[(&str, &str)]) -> OptionSource {
    OptionSource::inline(
        options
            .iter()
            .map(|(value, label)| ChoiceOption::new(*value, *label))
            .collect(),
    )
}

/// The search form: where to search, and the controls of each place.
///
/// The categories and the sources' filters are read from the server. Filters are read for the
/// pinned sources only, and a failure to read them leaves those sources searchable by query
/// alone.
///
/// # Errors
/// Any failure to read the categories or the pinned sources.
pub fn capabilities<H: Host>(host: &H) -> Result<SearchCapabilities> {
    let client = Client::connect(host)?;
    let config = client.config();

    let mut operations: Vec<Operation> = vec![queries::CATEGORIES.with(json!({}))];
    if let Some(pinned) = pinned_operation(config) {
        let ids: Vec<&str> = config.pinned.iter().map(SourceId::as_str).collect();
        operations.push(pinned);
        operations.push(queries::SOURCE_FILTERS.with(json!({ "ids": ids })));
    }
    let mut results = client.run_batch(&operations)?.into_iter();
    let categories: CategoriesData = data_of(results.next().ok_or(Failure::Unreadable)??)?;
    let sources: Vec<SourceNode> = match results.next() {
        Some(result) => {
            let data: SourcesData = data_of(result?)?;
            in_pinned_order(&data.sources.nodes, config)
        }
        None => Vec::new(),
    };
    // Filters that cannot be read leave a source without filter controls, never the form.
    let filters: Option<FiltersData> = results
        .next()
        .and_then(Result::ok)
        .and_then(|value| data_of(value).ok());

    let mut scopes = vec![ChoiceOption::new(LIBRARY, "My Suwayomi library")];
    if !sources.is_empty() {
        scopes.push(ChoiceOption::new(GLOBAL, "Pinned sources"));
    }
    for source in &sources {
        if let Some(id) = SourceId::parse(&source.id) {
            scopes.push(ChoiceOption::new(
                scope_value(&id),
                crate::mapping::truncate(source.display_name.trim(), 256),
            ));
        }
    }
    let default_scope = if sources.is_empty() { LIBRARY } else { GLOBAL };
    let scope = Control::select(
        SCOPE,
        "Search in",
        OptionSource::inline(scopes),
        Some(default_scope.to_owned()),
    );

    let mut category_options = vec![
        ChoiceOption::new("all", "All"),
        ChoiceOption::new("none", "Uncategorised"),
    ];
    category_options.extend(
        categories
            .categories
            .nodes
            .iter()
            .filter(|category| category.id > 0)
            .take(MAX_CATEGORIES)
            .map(|category| {
                let name = category.name.trim();
                ChoiceOption::new(
                    category.id.to_string(),
                    if name.is_empty() {
                        "Unnamed"
                    } else {
                        crate::mapping::truncate(name, 256)
                    },
                )
            }),
    );
    let in_library = |control: Control| control.visible_when(SCOPE, vec![LIBRARY.to_owned()]);
    let category = in_library(Control::select(
        LIB_CATEGORY,
        "Category",
        OptionSource::inline(category_options),
        Some("all".to_owned()),
    ));
    let status = in_library(Control::multi_select(
        LIB_STATUS,
        "Status",
        inline(&[
            ("ONGOING", "Ongoing"),
            ("COMPLETED", "Completed"),
            ("LICENSED", "Licensed"),
            ("PUBLISHING_FINISHED", "Publishing finished"),
            ("CANCELLED", "Cancelled"),
            ("ON_HIATUS", "On hiatus"),
        ]),
        Vec::new(),
    ));
    let genre = in_library(Control::text(LIB_GENRE, "Genre", ""));

    let mut sort = Control::select(
        SORT,
        "Library sort",
        OptionSource::inline(
            LibrarySort::ALL
                .iter()
                .map(|(_, id, label)| ChoiceOption::new(*id, *label))
                .collect(),
        ),
        Some(LibrarySort::AddedNewest.id().to_owned()),
    );
    sort.summary = Some("Applies to the library. A source sorts with its own filter.".to_owned());

    let mut form = SearchCapabilities {
        flags: SearchCapabilities::BROWSE
            | SearchCapabilities::SORT_WITH_QUERY
            | SearchCapabilities::FILTERS_WITH_QUERY
            | SearchCapabilities::SUGGESTIONS,
        sort: Some(sort),
        sections: vec![
            ControlSection::new("where", "Where").control(scope),
            ControlSection::new("library", "Library")
                .control(category)
                .control(status)
                .control(genre),
        ],
    };

    // The sort control, then the scope and library controls built so far.
    let mut controls = 1 + scopes_len(&form.sections);
    let mut options = LibrarySort::ALL.len()
        + form
            .sections
            .iter()
            .flat_map(|section| &section.controls)
            .map(inline_options)
            .sum::<usize>();
    let mut defaults: HashMap<String, String> = HashMap::new();
    let lists = filters.map(|data| data.sources.nodes).unwrap_or_default();
    for (position, source) in sources.iter().enumerate() {
        let Some(id) = SourceId::parse(&source.id) else {
            continue;
        };
        let Some(list) = lists.iter().find(|list| list.id == source.id) else {
            continue;
        };
        let source_form = FilterForm::build(&id, &list.filters);
        let (form_controls, form_options) = source_form.cost();
        if source_form.is_empty()
            || controls + form_controls > CONTROL_BUDGET
            || options + form_options > OPTION_BUDGET
        {
            continue;
        }
        let title = crate::mapping::truncate(source.display_name.trim(), 256);
        let mut section = ControlSection::new(format!("src-{position}"), title);
        for control in source_form.controls() {
            section = section.control(control.clone());
        }
        form.sections.push(section);
        // The SDK refuses a form beyond its byte budget, which would break search for every
        // source: a source whose controls would push it over is left out.
        if encoded_size(&form) > BYTE_BUDGET {
            form.sections.pop();
            continue;
        }
        controls += form_controls;
        options += form_options;
        defaults.extend(source_form.defaults());
    }
    host.with_memory(|memory| memory.filter_defaults = defaults);
    Ok(form)
}

/// The size of the form as it is sent to the host.
fn encoded_size(form: &SearchCapabilities) -> usize {
    ito_rs::postcard::to_allocvec(form).map_or(usize::MAX, |bytes| bytes.len())
}

fn scopes_len(sections: &[ControlSection]) -> usize {
    sections.iter().map(|section| section.controls.len()).sum()
}

fn inline_options(control: &Control) -> usize {
    match &control.kind {
        ControlKind::Select(SelectControl {
            options: OptionSource::Inline(options),
            ..
        })
        | ControlKind::MultiSelect(MultiSelectControl {
            options: OptionSource::Inline(options),
            ..
        }) => options.len(),
        _ => 0,
    }
}

// ---- reading a search request -------------------------------------------------------------

/// Where a search looks.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Scope {
    Library,
    Global,
    Source(SourceId),
}

/// The control values of a search request, parsed from the canonical strings Ito sends.
#[derive(Debug, Default)]
struct Controls {
    values: HashMap<String, ControlValue>,
}

impl Controls {
    fn parse(filters: &[FilterItem]) -> Self {
        let mut values = HashMap::new();
        for item in filters {
            let FilterValue::String(raw) = &item.value else {
                continue;
            };
            let Some(kind) = kind_of(&item.type_name) else {
                continue;
            };
            if let Ok(value) = kind.parse_value(raw) {
                values.insert(item.name.clone(), value);
            }
        }
        Self { values }
    }

    fn select(&self, id: &str) -> Option<&str> {
        match self.values.get(id) {
            Some(ControlValue::Select(Some(value))) => Some(value),
            _ => None,
        }
    }

    fn text(&self, id: &str) -> Option<&str> {
        match self.values.get(id) {
            Some(ControlValue::Text(value)) if !value.trim().is_empty() => Some(value.trim()),
            _ => None,
        }
    }

    fn multi(&self, id: &str) -> &[String] {
        match self.values.get(id) {
            Some(ControlValue::MultiSelect(values)) => values,
            _ => &[],
        }
    }

    fn scope(&self, has_pinned: bool) -> Result<Scope> {
        match self.select(SCOPE) {
            Some(LIBRARY) => Ok(Scope::Library),
            Some(GLOBAL) => Ok(Scope::Global),
            Some(other) => other
                .strip_prefix("s:")
                .and_then(SourceId::parse)
                .map(Scope::Source)
                .ok_or(Failure::InvalidLink),
            None if has_pinned => Ok(Scope::Global),
            None => Ok(Scope::Library),
        }
    }
}

/// A control declaration just good enough to read a canonical value of its wire type.
fn kind_of(wire_name: &str) -> Option<ControlKind> {
    Some(match wire_name {
        "toggle" => ControlKind::Toggle(ToggleControl {
            default_value: false,
        }),
        "text" => ControlKind::Text(TextControl {
            default_value: String::new(),
            placeholder: None,
            flags: 0,
        }),
        "select" => ControlKind::Select(SelectControl {
            options: OptionSource::Inline(Vec::new()),
            default_value: None,
        }),
        "multi_select" => ControlKind::MultiSelect(MultiSelectControl {
            options: OptionSource::Inline(Vec::new()),
            default_value: Vec::new(),
            max_selected: None,
        }),
        _ => return None,
    })
}

// ---- searching -----------------------------------------------------------------------------

/// A search.
///
/// # Errors
/// Any failure of the requests, [`Failure::SourceNotPinned`] for a source that is not pinned,
/// and [`Failure::FiltersChanged`] for filters the source no longer has.
pub fn search<H: Host>(
    host: &H,
    query: &str,
    page: i32,
    filters: &[FilterItem],
) -> Result<PageResult> {
    let client = Client::connect(host)?;
    let controls = Controls::parse(filters);
    let query = query.trim();
    match controls.scope(!client.config().pinned.is_empty())? {
        Scope::Library => {
            let category = match controls.select(LIB_CATEGORY) {
                None | Some("all") => Category::Any,
                Some("none") => Category::None,
                Some(id) => id
                    .parse()
                    .map(Category::One)
                    .map_err(|_| Failure::InvalidLink)?,
            };
            let filter = LibraryFilter {
                category,
                title: (!query.is_empty()).then(|| query.to_owned()),
                statuses: controls.multi(LIB_STATUS).to_vec(),
                genre: controls.text(LIB_GENRE).map(str::to_owned),
            };
            let sort = controls
                .select(SORT)
                .map_or(LibrarySort::AddedNewest, LibrarySort::from_id);
            library_page(&client, &filter, sort, page)
        }
        Scope::Source(id) => {
            if !client.config().pinned.contains(&id) {
                return Err(Failure::SourceNotPinned);
            }
            let changes = source_filter_changes(&client, &id, &controls)?;
            browse(
                &client,
                &id,
                BrowseKind::Search,
                page,
                Some(query),
                &changes,
            )
        }
        Scope::Global => global(&client, query, page),
    }
}

/// The `FilterChangeInput` list for the filter controls of `source` in a request.
///
/// A request whose controls are all at the defaults the form was built with needs nothing
/// from the server. Otherwise the source's filters are read again: positions are never
/// trusted from when the form was built.
fn source_filter_changes<H: Host>(
    client: &Client<'_, H>,
    source: &SourceId,
    controls: &Controls,
) -> Result<Vec<Value>> {
    let prefix = control_prefix(source);
    let supplied: HashMap<String, ControlValue> = controls
        .values
        .iter()
        .filter(|(id, _)| id.starts_with(&prefix))
        .map(|(id, value)| (id.clone(), value.clone()))
        .collect();
    if supplied.is_empty() {
        return Ok(Vec::new());
    }
    let at_defaults = client.host().with_memory(|memory| {
        supplied.iter().all(|(id, value)| {
            memory
                .filter_defaults
                .get(id)
                .is_some_and(|default| *default == value.canonical())
        })
    });
    if at_defaults {
        return Ok(Vec::new());
    }
    let data: FiltersData =
        client.run(&queries::SOURCE_FILTERS.with(json!({ "ids": [source.as_str()] })))?;
    let list = data
        .sources
        .nodes
        .into_iter()
        .find(|list| list.id == source.as_str())
        .ok_or(Failure::SourceGone)?;
    let form = FilterForm::build(source, &list.filters);
    form.check(supplied.keys().map(String::as_str))?;
    form.changes(&supplied)
}

/// A source's page as global search receives it.
struct SourceResult {
    source: SourceId,
    entries: Vec<MangaNode>,
    has_next_page: bool,
}

/// Searches every pinned source and merges the results.
///
/// Each source is asked for the same page, in JSON-array POSTs of at most [`BATCH_SIZE`]. A
/// source that fails is skipped; only when every one fails is the first failure returned. A
/// source that has no further page for this query is remembered, because the Local source
/// ignores the page number and would return the same list again.
fn global<H: Host>(client: &Client<'_, H>, query: &str, page: i32) -> Result<PageResult> {
    let sources = pinned(client)?;
    let page = page.max(1);
    let kind = if query.is_empty() {
        BrowseKind::Popular
    } else {
        BrowseKind::Search
    };

    let active: Vec<(SourceId, &SourceNode)> = sources
        .iter()
        .filter_map(|source| SourceId::parse(&source.id).map(|id| (id, source)))
        .take(MAX_PINNED)
        .filter(|(id, _)| {
            let ended = client.host().with_memory(|memory| {
                memory
                    .ended
                    .get(&(id.as_str().to_owned(), query.to_owned()))
                    .copied()
            });
            ended.is_none_or(|last| page <= last)
        })
        .collect();
    if active.is_empty() {
        return Ok(PageResult {
            entries: Vec::new(),
            has_next_page: false,
        });
    }

    let mut results: Vec<SourceResult> = Vec::new();
    let mut first_failure: Option<Failure> = None;
    for chunk in active.chunks(BATCH_SIZE) {
        let operations: Vec<Operation> = chunk
            .iter()
            .map(|(id, _)| {
                queries::BROWSE.with(browse_input(id.as_str(), kind, page, Some(query), &[]))
            })
            .collect();
        for ((id, _), outcome) in chunk.iter().zip(client.run_batch(&operations)?) {
            match outcome.and_then(data_of::<BrowseData>) {
                Ok(data) => results.push(SourceResult {
                    source: id.clone(),
                    entries: data.page.mangas,
                    has_next_page: data.page.has_next_page,
                }),
                Err(failure) => {
                    first_failure.get_or_insert(failure);
                }
            }
        }
    }
    if results.is_empty() {
        return Err(first_failure.unwrap_or(Failure::Unreadable));
    }

    client.host().with_memory(|memory| {
        for result in results.iter().filter(|result| !result.has_next_page) {
            let key = (result.source.as_str().to_owned(), query.to_owned());
            let ended = memory.ended.entry(key).or_insert(page);
            *ended = (*ended).min(page);
        }
    });

    let has_next_page = results.iter().any(|result| result.has_next_page);
    Ok(PageResult {
        entries: merge_round_robin(&results),
        has_next_page,
    })
}

/// The first of each source, then the second of each, and so on, so every source's own
/// ranking is kept. A title already listed is skipped.
fn merge_round_robin(results: &[SourceResult]) -> Vec<Manga> {
    let longest = results
        .iter()
        .map(|result| result.entries.len())
        .max()
        .unwrap_or(0);
    let mut seen: HashSet<i32> = HashSet::new();
    let mut merged = Vec::new();
    for rank in 0..longest {
        for result in results {
            if let Some(node) = result.entries.get(rank)
                && seen.insert(node.id)
            {
                merged.push(mapping::card(node));
            }
        }
    }
    merged
}

// ---- suggestions ---------------------------------------------------------------------------

/// Library titles that contain the query. Suggestions are a convenience, so a failure of any
/// kind is no suggestions rather than an error.
pub fn suggestions<H: Host>(host: &H, query: &str) -> Vec<SearchSuggestion> {
    let query = query.trim();
    if query.chars().count() < SUGGESTION_MIN_CHARS {
        return Vec::new();
    }
    let Ok(client) = Client::connect(host) else {
        return Vec::new();
    };
    let Ok(data) = client
        .run::<crate::dto::SuggestionsData>(&queries::SUGGESTIONS.with(json!({ "q": query })))
    else {
        return Vec::new();
    };
    let mut seen: HashSet<String> = HashSet::new();
    data.mangas
        .nodes
        .into_iter()
        .map(|node| node.title.trim().to_owned())
        .filter(|title| {
            !title.is_empty()
                && title.len() <= SUGGESTION_MAX_BYTES
                && !title.chars().any(char::is_control)
                && seen.insert(title.to_lowercase())
        })
        .take(SUGGESTION_LIMIT)
        .map(|title| SearchSuggestion {
            query: title,
            subtitle: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeHost, GRAPHQL, fixtures, message};
    use ito_rs::controls::validate_capabilities;

    const MD_EN: &str = "2499283573021220255";
    const MD_ALL: &str = "6404943692147160087";

    fn item(kind: &str, name: &str, value: &str) -> FilterItem {
        FilterItem {
            type_name: kind.to_owned(),
            name: name.to_owned(),
            value: FilterValue::String(value.to_owned()),
        }
    }

    fn scope(value: &str) -> FilterItem {
        item("select", SCOPE, value)
    }

    fn titles(page: &PageResult) -> Vec<&str> {
        page.entries
            .iter()
            .map(|entry| entry.title.as_str())
            .collect()
    }

    /// The categories, pinned sources and their filters, as one capabilities fetch asks.
    fn capabilities_host(pinned: &str) -> FakeHost {
        let batch = format!(
            "[{categories},{sources},{filters}]",
            categories = data_of_fixture(fixtures::CATEGORIES),
            sources = data_of_fixture(fixtures::SOURCES),
            filters = data_of_fixture(fixtures::FILTERS_MD),
        );
        FakeHost::configured()
            .setting("pinned_sources", pinned)
            .graphql(
                &[
                    "query Categories",
                    "query SourcesById",
                    "query SourceFilters",
                ],
                batch,
            )
    }

    fn data_of_fixture(fixture: &str) -> &str {
        fixture.trim()
    }

    // ---- the form ------------------------------------------------------------------------

    #[test]
    fn the_form_is_valid_and_defaults_to_the_library_without_pinned_sources() {
        let host = FakeHost::configured().graphql(
            &["query Categories"],
            format!("[{}]", fixtures::CATEGORIES.trim()),
        );
        let form = capabilities(&host).unwrap();
        validate_capabilities(&form).expect("the SDK accepts the form");
        assert_eq!(
            form.flags,
            SearchCapabilities::BROWSE
                | SearchCapabilities::SORT_WITH_QUERY
                | SearchCapabilities::FILTERS_WITH_QUERY
                | SearchCapabilities::SUGGESTIONS
        );
        let controls = form.controls();
        let scope = controls.iter().find(|c| c.id == SCOPE).unwrap();
        let ControlKind::Select(select) = &scope.kind else {
            panic!("the scope is a select");
        };
        assert_eq!(select.default_value.as_deref(), Some("library"));
        let OptionSource::Inline(options) = &select.options else {
            panic!("inline");
        };
        assert_eq!(options.len(), 1);
        assert_eq!(form.sections[0].controls[0].id, SCOPE, "scope comes first");
        assert!(host.memory().filter_defaults.is_empty());
    }

    #[test]
    fn the_library_filters_list_the_servers_categories_without_the_virtual_default() {
        let host = FakeHost::configured().graphql(
            &["query Categories"],
            format!("[{}]", fixtures::CATEGORIES.trim()),
        );
        let form = capabilities(&host).unwrap();
        let category = form
            .controls()
            .into_iter()
            .find(|c| c.id == LIB_CATEGORY)
            .unwrap();
        let ControlKind::Select(select) = &category.kind else {
            panic!("a select");
        };
        let OptionSource::Inline(options) = &select.options else {
            panic!("inline");
        };
        let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["All", "Uncategorised", "Reading Now", "Favorites"]);
        assert_eq!(options[2].value, "1");
        for id in [LIB_CATEGORY, LIB_STATUS, LIB_GENRE] {
            let control = form.controls().into_iter().find(|c| c.id == id).unwrap();
            assert_eq!(control.visible_when[0].any_of, ["library"]);
        }
        let sort = form.sort.as_ref().unwrap();
        assert!(sort.visible_when.is_empty());
    }

    #[test]
    fn pinned_sources_become_scopes_with_their_own_filter_controls() {
        let host = capabilities_host(&format!("[\"{MD_EN}\",\"{MD_ALL}\"]"));
        let form = capabilities(&host).unwrap();
        validate_capabilities(&form).expect("the SDK accepts the form");
        assert_eq!(
            host.operations(),
            [
                "query Categories",
                "query SourcesById",
                "query SourceFilters"
            ]
        );

        let scope = form.controls().into_iter().find(|c| c.id == SCOPE).unwrap();
        let ControlKind::Select(select) = &scope.kind else {
            panic!("a select");
        };
        assert_eq!(select.default_value.as_deref(), Some("global"));
        let OptionSource::Inline(options) = &select.options else {
            panic!("inline");
        };
        let values: Vec<&str> = options.iter().map(|o| o.value.as_str()).collect();
        assert_eq!(
            values,
            [
                "library",
                "global",
                &format!("s:{MD_EN}"),
                &format!("s:{MD_ALL}")
            ]
        );
        assert_eq!(options[2].label, "MangaDex (EN)");

        // MangaDex EN has 13 filters (18 controls); the other source has no filter list in the
        // fixture, so it gets none.
        let section = form.sections.iter().find(|s| s.id == "src-0").unwrap();
        assert_eq!(section.title, "MangaDex (EN)");
        assert_eq!(section.controls.len(), 18);
        assert!(form.sections.iter().all(|s| s.id != "src-1"));
        assert!(!host.memory().filter_defaults.is_empty());
    }

    #[test]
    fn a_failure_to_read_filters_leaves_the_form_without_them() {
        let batch = format!(
            "[{},{},{}]",
            fixtures::CATEGORIES.trim(),
            fixtures::SOURCES.trim(),
            fixtures::ERR_UNKNOWN_SOURCE.trim()
        );
        let host = FakeHost::configured()
            .setting("pinned_sources", &format!("[\"{MD_EN}\"]"))
            .graphql(&["query Categories"], batch);
        let form = capabilities(&host).unwrap();
        validate_capabilities(&form).unwrap();
        assert!(form.sections.iter().all(|s| !s.id.starts_with("src-")));
    }

    #[test]
    fn a_failure_to_read_the_categories_is_an_error() {
        let batch = format!("[{}]", fixtures::ERR_VALIDATION.trim());
        let host = FakeHost::configured().graphql(&["query Categories"], batch);
        assert_eq!(
            message(capabilities(&host).unwrap_err()),
            crate::error::UNSUPPORTED_VERSION
        );
    }

    #[test]
    fn a_source_whose_labels_would_exceed_the_byte_budget_is_left_out() {
        // Synthetic: six sources, each with ten selects of 25 options whose labels are 250 bytes
        // long (about 65 KB per source). Controls (60) and options (1500) stay within their own
        // budgets; only the 256 KiB the SDK allows for the whole form runs out.
        let label = "x".repeat(250);
        let values: Vec<String> = (0..25).map(|n| format!("\"{n}{label}\"")).collect();
        let select = |name: String| {
            format!(
                r#"{{"__typename":"SelectFilter","name":"{name}","selectDefault":0,"values":[{}]}}"#,
                values.join(",")
            )
        };
        let ids = ["1", "2", "3", "4", "5", "6"];
        let source_nodes: Vec<String> = ids
            .iter()
            .map(|id| {
                format!(
                    r#"{{"id":"{id}","name":"S","lang":"en","displayName":"Source {id}","contentWarning":"SAFE","supportsLatest":true,"extension":null}}"#
                )
            })
            .collect();
        let filter_nodes: Vec<String> = ids
            .iter()
            .map(|id| {
                let selects: Vec<String> = (0..10).map(|n| select(format!("F{n}"))).collect();
                format!(r#"{{"id":"{id}","filters":[{}]}}"#, selects.join(","))
            })
            .collect();
        let batch = format!(
            r#"[{categories},{{"data":{{"sources":{{"nodes":[{sources}]}}}}}},{{"data":{{"sources":{{"nodes":[{filters}]}}}}}}]"#,
            categories = fixtures::CATEGORIES.trim(),
            sources = source_nodes.join(","),
            filters = filter_nodes.join(","),
        );
        let host = FakeHost::configured()
            .setting("pinned_sources", r#"["1","2","3","4","5","6"]"#)
            .graphql(&["query Categories"], batch);
        let form = capabilities(&host).unwrap();
        validate_capabilities(&form).expect("the SDK accepts the form");
        assert!(encoded_size(&form) <= BYTE_BUDGET);
        let with_filters = form
            .sections
            .iter()
            .filter(|section| section.id.starts_with("src-"))
            .count();
        assert!(
            (1..6).contains(&with_filters),
            "some sources fit and not all: {with_filters}"
        );
        assert_eq!(
            host.memory().filter_defaults.len(),
            with_filters * 10,
            "defaults only for the controls that exist"
        );
    }

    #[test]
    fn sources_whose_filters_do_not_fit_the_budget_are_still_searchable_by_query() {
        // Synthetic: eight pinned sources, each with three selects of 250 options. The form has
        // 1800 inline options to spare, so only the first two sources get filter controls.
        let ids: Vec<String> = (1..=8).map(|n| n.to_string()).collect();
        let source_nodes: Vec<String> = ids
            .iter()
            .map(|id| {
                format!(
                    r#"{{"id":"{id}","name":"S{id}","lang":"en","displayName":"Source {id}","contentWarning":"SAFE","supportsLatest":true,"extension":null}}"#
                )
            })
            .collect();
        let values: Vec<String> = (0..250).map(|n| format!("\"Option {n}\"")).collect();
        let select = |name: &str| {
            format!(
                r#"{{"__typename":"SelectFilter","name":"{name}","selectDefault":0,"values":[{}]}}"#,
                values.join(",")
            )
        };
        let filter_nodes: Vec<String> = ids
            .iter()
            .map(|id| {
                format!(
                    r#"{{"id":"{id}","filters":[{},{},{}]}}"#,
                    select("A"),
                    select("B"),
                    select("C")
                )
            })
            .collect();
        let batch = format!(
            r#"[{categories},{{"data":{{"sources":{{"nodes":[{sources}]}}}}}},{{"data":{{"sources":{{"nodes":[{filters}]}}}}}}]"#,
            categories = fixtures::CATEGORIES.trim(),
            sources = source_nodes.join(","),
            filters = filter_nodes.join(","),
        );
        let pinned = format!("[\"{}\"]", ids.join("\",\""));
        let host = FakeHost::configured()
            .setting("pinned_sources", &pinned)
            .graphql(&["query Categories"], batch);
        let form = capabilities(&host).unwrap();
        validate_capabilities(&form).expect("the SDK accepts the form");

        let with_filters: Vec<&str> = form
            .sections
            .iter()
            .filter(|section| section.id.starts_with("src-"))
            .map(|section| section.title.as_str())
            .collect();
        assert_eq!(with_filters, ["Source 1", "Source 2"]);
        let scope = form.controls().into_iter().find(|c| c.id == SCOPE).unwrap();
        let ControlKind::Select(select) = &scope.kind else {
            panic!("a select");
        };
        let OptionSource::Inline(options) = &select.options else {
            panic!("inline");
        };
        assert_eq!(options.len(), 10, "every source is still a place to search");
        assert_eq!(
            host.memory().filter_defaults.len(),
            6,
            "defaults for the controls that exist"
        );
    }

    // ---- library --------------------------------------------------------------------------

    fn library_host(response: &str) -> FakeHost {
        FakeHost::configured().graphql(&["query Library"], response)
    }

    #[test]
    fn library_search_composes_the_filters() {
        let host = library_host(fixtures::LIBRARY_CATEGORY);
        let page = search(
            &host,
            " beta ",
            1,
            &[
                scope("library"),
                item("select", LIB_CATEGORY, "1"),
                item("multi_select", LIB_STATUS, r#"["ONGOING","COMPLETED"]"#),
                item("text", LIB_GENRE, " comedy "),
                item("select", SORT, "title_asc"),
            ],
        )
        .unwrap();
        assert_eq!(titles(&page), ["Synthetic Beta"]);
        let variables = &host.graphql_bodies()[0]["variables"];
        assert_eq!(
            variables["filter"],
            json!({
                "inLibrary": { "equalTo": true },
                "categoryId": { "equalTo": 1 },
                "title": { "includesInsensitive": "beta" },
                "status": { "in": ["ONGOING", "COMPLETED"] },
                "genre": { "includesInsensitive": "comedy" },
            })
        );
        assert_eq!(variables["order"], json!([{ "by": "TITLE" }]));
        assert_eq!(
            (variables["first"].as_i64(), variables["offset"].as_i64()),
            (Some(30), Some(0))
        );
    }

    #[test]
    fn library_categories_all_none_and_one() {
        let one = |value: &str| {
            let host = library_host(fixtures::LIBRARY_PAGE);
            search(
                &host,
                "",
                1,
                &[scope("library"), item("select", LIB_CATEGORY, value)],
            )
            .unwrap();
            host.graphql_bodies()[0]["variables"]["filter"].clone()
        };
        assert_eq!(one("all"), json!({ "inLibrary": { "equalTo": true } }));
        assert_eq!(
            one("none"),
            json!({ "inLibrary": { "equalTo": true }, "categoryId": { "isNull": true } })
        );
        assert_eq!(
            one("2"),
            json!({ "inLibrary": { "equalTo": true }, "categoryId": { "equalTo": 2 } })
        );
    }

    #[test]
    fn library_pages_are_offsets_and_know_when_more_remain() {
        let two_of_three = fixtures::LIBRARY_PAGE.replace("\"totalCount\":3", "\"totalCount\":90");
        let host = library_host(&two_of_three);
        let page = search(&host, "", 2, &[scope("library")]).unwrap();
        assert!(page.has_next_page, "30 + 3 of 90");
        assert_eq!(host.graphql_bodies()[0]["variables"]["offset"], 30);
        let host = library_host(fixtures::LIBRARY_PAGE);
        assert!(
            !search(&host, "", 1, &[scope("library")])
                .unwrap()
                .has_next_page
        );
    }

    #[test]
    fn every_library_sort_is_a_server_order() {
        for (id, expected) in [
            (
                "added_desc",
                json!([{ "by": "IN_LIBRARY_AT", "byType": "DESC" }, { "by": "TITLE" }]),
            ),
            (
                "added_asc",
                json!([{ "by": "IN_LIBRARY_AT", "byType": "ASC" }, { "by": "TITLE" }]),
            ),
            ("title_asc", json!([{ "by": "TITLE" }])),
            ("title_desc", json!([{ "by": "TITLE", "byType": "DESC" }])),
            (
                "fetched_desc",
                json!([{ "by": "LAST_FETCHED_AT", "byType": "DESC" }, { "by": "TITLE" }]),
            ),
        ] {
            let host = library_host(fixtures::LIBRARY_PAGE);
            search(&host, "", 1, &[scope("library"), item("select", SORT, id)]).unwrap();
            assert_eq!(
                host.graphql_bodies()[0]["variables"]["order"],
                expected,
                "{id}"
            );
        }
    }

    #[test]
    fn without_a_form_the_default_scope_depends_on_pinned_sources() {
        let host = library_host(fixtures::LIBRARY_PAGE);
        assert!(
            search(&host, "", 1, &[]).is_ok(),
            "no pinned sources: the library"
        );

        let host = FakeHost::configured()
            .setting("pinned_sources", r#"["0"]"#)
            .graphql(&["query SourcesById"], fixtures::SOURCES)
            .graphql(
                &["mutation Browse"],
                format!("[{}]", fixtures::BROWSE_LOCAL_POPULAR.trim()),
            );
        let page = search(&host, "", 1, &[]).unwrap();
        assert_eq!(page.entries.len(), 3);
        assert_eq!(host.operations(), ["query SourcesById", "mutation Browse"]);
    }

    #[test]
    fn a_scope_that_is_not_a_scope_is_refused() {
        let host = FakeHost::configured();
        for bad in ["s:abc", "s:", "nowhere", "S:1"] {
            assert!(
                matches!(
                    search(&host, "", 1, &[scope(bad)]),
                    Err(Failure::InvalidLink)
                ),
                "{bad}"
            );
        }
        assert!(host.requests().is_empty());
    }

    // ---- one source -----------------------------------------------------------------------

    fn source_host() -> FakeHost {
        FakeHost::configured().setting("pinned_sources", &format!("[\"{MD_EN}\"]"))
    }

    fn md_scope() -> FilterItem {
        scope(&format!("s:{MD_EN}"))
    }

    /// What Ito sends for a form: every control at its default, searching MangaDex EN.
    fn dense_filters(form: &SearchCapabilities) -> Vec<FilterItem> {
        form.controls()
            .into_iter()
            .filter(|control| control.id != SCOPE)
            .filter_map(|control| {
                Some(FilterItem {
                    type_name: control.kind.wire_name().to_owned(),
                    name: control.id.clone(),
                    value: FilterValue::String(control.kind.default_value()?.canonical()),
                })
            })
            .chain([md_scope()])
            .collect()
    }

    #[test]
    fn a_source_search_sends_the_query_and_page_without_filters_when_none_changed() {
        let host = source_host().graphql(&["mutation Browse"], fixtures::BROWSE_MD_SEARCH);
        let page = search(&host, "berserk", 2, &[md_scope()]).unwrap();
        assert_eq!(page.entries.len(), 20);
        assert!(page.has_next_page);
        let input = &host.graphql_bodies()[0]["variables"]["input"];
        assert_eq!(
            *input,
            json!({ "source": MD_EN, "type": "SEARCH", "page": 2, "query": "berserk" })
        );
        assert_eq!(host.operations(), ["mutation Browse"], "no filter lookup");
    }

    #[test]
    fn an_empty_query_still_searches_so_filters_apply() {
        let host = source_host().graphql(&["mutation Browse"], fixtures::BROWSE_MD_SEARCH);
        search(&host, "  ", 1, &[md_scope()]).unwrap();
        let input = &host.graphql_bodies()[0]["variables"]["input"];
        assert_eq!(
            *input,
            json!({ "source": MD_EN, "type": "SEARCH", "page": 1 })
        );
    }

    #[test]
    fn a_source_search_with_changed_filters_reads_the_filters_and_sends_the_changes() {
        // Build the form the host would have shown, to get real control ids.
        let host = source_host()
            .graphql(&["query SourceFilters"], fixtures::FILTERS_MD)
            .graphql(&["mutation Browse"], fixtures::BROWSE_MD_FILTERED);
        let form = {
            let ids = capabilities_host(&format!("[\"{MD_EN}\"]"));
            capabilities(&ids).unwrap()
        };
        let control = |path: &str, role: char| -> String {
            let prefix = format!("f.{MD_EN}.{path}.{role}.");
            form.controls()
                .into_iter()
                .find(|c| c.id.starts_with(&prefix))
                .unwrap()
                .id
        };
        let mut filters = dense_filters(&form);
        // The user chose Completed, sorted by follows, included Comedy and excluded Gore.
        let set = |filters: &mut Vec<FilterItem>, id: String, value: &str| {
            filters.iter_mut().find(|f| f.name == id).unwrap().value =
                FilterValue::String(value.to_owned());
        };
        set(&mut filters, control("5", 'v'), r#"["1"]"#);
        set(&mut filters, control("6", 'v'), "2:d");
        set(&mut filters, control("11", 'i'), r#"["3"]"#);
        set(&mut filters, control("9", 'x'), r#"["0"]"#);

        let page = search(&host, "", 1, &filters).unwrap();
        assert_eq!(page.entries.len(), 20);
        assert_eq!(
            host.operations(),
            ["query SourceFilters", "mutation Browse"]
        );
        let input = &host.graphql_bodies()[1]["variables"]["input"];
        assert_eq!(
            input["filters"],
            json!([
                { "position": 5, "groupChange": { "position": 1, "checkBoxState": true } },
                { "position": 6, "sortState": { "index": 2, "ascending": false } },
                { "position": 9, "groupChange": { "position": 0, "triState": "EXCLUDE" } },
                { "position": 11, "groupChange": { "position": 3, "triState": "INCLUDE" } },
            ])
        );
    }

    #[test]
    fn a_form_at_its_defaults_needs_no_filter_lookup() {
        // The same wasm instance served the form, so it remembers the defaults.
        let host = capabilities_host(&format!("[\"{MD_EN}\"]"))
            .graphql(&["mutation Browse"], fixtures::BROWSE_MD_SEARCH);
        let form = capabilities(&host).unwrap();
        search(&host, "one piece", 1, &dense_filters(&form)).unwrap();
        assert_eq!(
            host.operations(),
            [
                "query Categories",
                "query SourcesById",
                "query SourceFilters",
                "mutation Browse"
            ],
            "no second filter lookup"
        );
        assert!(
            host.graphql_bodies().last().unwrap()["variables"]["input"]
                .get("filters")
                .is_none()
        );
    }

    #[test]
    fn a_new_instance_has_no_remembered_defaults_and_reads_the_filters_once() {
        let form_host = capabilities_host(&format!("[\"{MD_EN}\"]"));
        let form = capabilities(&form_host).unwrap();
        let host = source_host()
            .graphql(&["query SourceFilters"], fixtures::FILTERS_MD)
            .graphql(&["mutation Browse"], fixtures::BROWSE_MD_SEARCH);
        search(&host, "one piece", 1, &dense_filters(&form)).unwrap();
        assert_eq!(
            host.operations(),
            ["query SourceFilters", "mutation Browse"]
        );
        assert!(
            host.graphql_bodies()[1]["variables"]["input"]
                .get("filters")
                .is_none(),
            "every control was at its default"
        );
    }

    #[test]
    fn filters_from_a_changed_source_are_refused_not_applied() {
        let stale = format!("f.{MD_EN}.1.v.zzzz");
        let host = source_host().graphql(&["query SourceFilters"], fixtures::FILTERS_MD);
        let outcome = search(&host, "x", 1, &[md_scope(), item("toggle", &stale, "true")]);
        assert_eq!(message(outcome.unwrap_err()), crate::error::FILTERS_CHANGED);
        assert_eq!(
            host.operations(),
            ["query SourceFilters"],
            "nothing was searched"
        );
    }

    #[test]
    fn a_source_that_is_gone_is_reported() {
        let host =
            source_host().graphql(&["query SourceFilters"], fixtures::FILTERS_MISSING_SOURCE);
        let outcome = search(
            &host,
            "x",
            1,
            &[
                md_scope(),
                item("toggle", &format!("f.{MD_EN}.1.v.abcd"), "true"),
            ],
        );
        assert_eq!(message(outcome.unwrap_err()), crate::error::SOURCE_GONE);
    }

    #[test]
    fn a_source_that_is_not_pinned_is_not_searched() {
        let host = FakeHost::configured();
        let outcome = search(&host, "x", 1, &[md_scope()]);
        assert_eq!(
            message(outcome.unwrap_err()),
            crate::error::SOURCE_NOT_PINNED
        );
        assert!(host.requests().is_empty());
    }

    // ---- global ---------------------------------------------------------------------------

    fn global_host() -> FakeHost {
        FakeHost::configured()
            .setting(
                "pinned_sources",
                &format!("[\"0\",\"{MD_EN}\",\"{MD_ALL}\"]"),
            )
            .graphql(&["query SourcesById"], fixtures::SOURCES)
    }

    fn array_of(parts: &[&str]) -> String {
        format!(
            "[{}]",
            parts.iter().map(|p| p.trim()).collect::<Vec<_>>().join(",")
        )
    }

    #[test]
    fn global_search_merges_round_robin_and_drops_duplicates() {
        let host = global_host().graphql(
            &["mutation Browse"],
            array_of(&[
                fixtures::BROWSE_LOCAL_SEARCH,
                fixtures::BROWSE_MD_SEARCH,
                fixtures::BROWSE_LOCAL_SEARCH,
            ]),
        );
        let page = search(&host, "beta", 1, &[scope("global")]).unwrap();
        // Local has one title (also returned by the third source, a duplicate); MangaDex has 20.
        assert_eq!(page.entries.len(), 21);
        assert_eq!(page.entries[0].title, "Synthetic Beta");
        let first_mangadex: Value = serde_json::from_str(fixtures::BROWSE_MD_SEARCH).unwrap();
        assert_eq!(
            page.entries[1].title,
            first_mangadex["data"]["fetchSourceManga"]["mangas"][0]["title"]
                .as_str()
                .unwrap(),
            "the second source's first title comes right after the first source's"
        );
        assert!(page.has_next_page, "MangaDex has more");
    }

    #[test]
    fn global_search_sends_one_array_post_with_one_operation_per_source() {
        let host = global_host().graphql(
            &["mutation Browse"],
            array_of(&[
                fixtures::BROWSE_LOCAL_SEARCH,
                fixtures::BROWSE_MD_SEARCH,
                fixtures::BROWSE_MD_SEARCH,
            ]),
        );
        search(&host, "x", 3, &[scope("global")]).unwrap();
        let batch = &host.graphql_bodies()[1];
        let operations = batch.as_array().expect("one array POST");
        assert_eq!(operations.len(), 3);
        let sources: Vec<&str> = operations
            .iter()
            .map(|op| op["variables"]["input"]["source"].as_str().unwrap())
            .collect();
        assert_eq!(sources, ["0", MD_EN, MD_ALL], "pinned order");
        for op in operations {
            assert_eq!(op["variables"]["input"]["type"], "SEARCH");
            assert_eq!(op["variables"]["input"]["page"], 3);
            assert_eq!(op["variables"]["input"]["query"], "x");
        }
    }

    #[test]
    fn global_search_chunks_sources_in_fours() {
        let ids: Vec<String> = (1..=6).map(|n| format!("\"{n}\"")).collect();
        let sources_fixture = {
            let nodes: Vec<String> = (1..=6)
                .map(|n| format!(
                    r#"{{"id":"{n}","name":"S{n}","lang":"en","displayName":"S{n}","contentWarning":"SAFE","supportsLatest":true,"extension":null}}"#
                ))
                .collect();
            format!(
                r#"{{"data":{{"sources":{{"nodes":[{}]}}}}}}"#,
                nodes.join(",")
            )
        };
        let one = r#"{"data":{"fetchSourceManga":{"hasNextPage":false,"mangas":[]}}}"#;
        let host = FakeHost::configured()
            .setting("pinned_sources", &format!("[{}]", ids.join(",")))
            .graphql(&["query SourcesById"], sources_fixture)
            .graphql(
                &["mutation Browse", "\"source\":\"5\""],
                array_of(&[one, one]),
            )
            .graphql(&["mutation Browse"], array_of(&[one, one, one, one]));
        search(&host, "x", 1, &[scope("global")]).unwrap();
        let sizes: Vec<usize> = host
            .graphql_bodies()
            .iter()
            .skip(1)
            .map(|body| body.as_array().unwrap().len())
            .collect();
        assert_eq!(sizes, [4, 2]);
    }

    #[test]
    fn an_empty_query_browses_the_popular_titles() {
        let host = global_host().graphql(
            &["mutation Browse"],
            array_of(&[
                fixtures::BROWSE_LOCAL_POPULAR,
                fixtures::BROWSE_MD_POPULAR_P1,
                fixtures::BROWSE_MD_POPULAR_P2,
            ]),
        );
        search(&host, "", 1, &[scope("global")]).unwrap();
        let first = &host.graphql_bodies()[1][0]["variables"]["input"];
        assert_eq!(first["type"], "POPULAR");
        assert!(first.get("query").is_none());
    }

    #[test]
    fn a_source_that_ran_out_is_skipped_on_later_pages_of_the_same_query() {
        let host = global_host()
            .graphql(
                &["mutation Browse", "\"page\":1"],
                array_of(&[
                    fixtures::BROWSE_LOCAL_SEARCH,
                    fixtures::BROWSE_MD_SEARCH,
                    fixtures::BROWSE_MD_SEARCH,
                ]),
            )
            .graphql(
                &["mutation Browse", "\"page\":2"],
                array_of(&[
                    fixtures::BROWSE_MD_POPULAR_P2,
                    fixtures::BROWSE_MD_POPULAR_P2,
                ]),
            );
        let first = search(&host, "alpha", 1, &[scope("global")]).unwrap();
        assert!(first.has_next_page);
        assert_eq!(
            host.memory()
                .ended
                .get(&("0".to_owned(), "alpha".to_owned())),
            Some(&1),
            "the Local source reported no next page"
        );
        search(&host, "alpha", 2, &[scope("global")]).unwrap();
        let second = &host
            .graphql_bodies()
            .last()
            .unwrap()
            .as_array()
            .unwrap()
            .clone();
        let sources: Vec<&str> = second
            .iter()
            .map(|op| op["variables"]["input"]["source"].as_str().unwrap())
            .collect();
        assert_eq!(sources, [MD_EN, MD_ALL], "Local is not asked again");

        // Another query asks it again.
        let host2 = global_host().graphql(
            &["mutation Browse"],
            array_of(&[
                fixtures::BROWSE_LOCAL_SEARCH,
                fixtures::BROWSE_MD_SEARCH,
                fixtures::BROWSE_MD_SEARCH,
            ]),
        );
        host2.with_memory(|memory| {
            memory.ended.insert(("0".into(), "alpha".into()), 1);
        });
        search(&host2, "beta", 2, &[scope("global")]).unwrap();
        assert_eq!(host2.graphql_bodies()[1].as_array().unwrap().len(), 3);
    }

    #[test]
    fn a_failing_source_is_skipped_and_the_rest_are_shown() {
        let host = global_host().graphql(
            &["mutation Browse"],
            array_of(&[
                fixtures::BROWSE_LOCAL_SEARCH,
                fixtures::ERR_UNKNOWN_SOURCE,
                fixtures::BROWSE_MD_SEARCH,
            ]),
        );
        let page = search(&host, "x", 1, &[scope("global")]).unwrap();
        assert_eq!(page.entries.len(), 21);
    }

    #[test]
    fn when_every_source_fails_the_first_failure_is_returned() {
        let host = global_host().graphql(
            &["mutation Browse"],
            array_of(&[
                fixtures::ERR_UNKNOWN_SOURCE,
                fixtures::ERR_FILTER_KIND,
                fixtures::ERR_UNKNOWN_SOURCE,
            ]),
        );
        let failure = search(&host, "x", 1, &[scope("global")]).unwrap_err();
        assert_eq!(message(failure), crate::error::SOURCE_GONE);
    }

    #[test]
    fn adult_only_sources_are_not_searched_unless_chosen() {
        let adult = fixtures::SOURCES.replacen("\"MIXED\"", "\"NSFW\"", 1);
        let host = FakeHost::configured()
            .setting(
                "pinned_sources",
                &format!("[\"0\",\"{MD_EN}\",\"{MD_ALL}\"]"),
            )
            .graphql(&["query SourcesById"], &adult)
            .graphql(
                &["mutation Browse"],
                array_of(&[fixtures::BROWSE_LOCAL_SEARCH, fixtures::BROWSE_MD_SEARCH]),
            );
        search(&host, "x", 1, &[scope("global")]).unwrap();
        let operations = host.graphql_bodies()[1].as_array().unwrap().len();
        assert_eq!(operations, 2, "the adult-only source is skipped");
    }

    #[test]
    fn with_nothing_pinned_global_search_is_empty() {
        let host = FakeHost::configured();
        let page = search(&host, "x", 1, &[scope("global")]).unwrap();
        assert!(page.entries.is_empty() && !page.has_next_page);
        assert!(host.requests().is_empty());
    }

    #[test]
    fn round_robin_keeps_each_sources_ranking() {
        let node = |id: i32| -> MangaNode {
            serde_json::from_value(json!({
                "id": id, "sourceId": "0", "url": format!("u{id}"), "title": format!("T{id}"),
                "thumbnailUrl": null, "thumbnailUrlLastFetched": "0", "source": null
            }))
            .unwrap()
        };
        let result = |source: &str, ids: &[i32]| SourceResult {
            source: SourceId::parse(source).unwrap(),
            entries: ids.iter().map(|id| node(*id)).collect(),
            has_next_page: false,
        };
        let merged = merge_round_robin(&[
            result("1", &[1, 2, 3]),
            result("2", &[10, 2]),
            result("3", &[20]),
        ]);
        let order: Vec<&str> = merged.iter().map(|m| m.title.as_str()).collect();
        assert_eq!(order, ["T1", "T10", "T20", "T2", "T3"]);
    }

    // ---- suggestions ----------------------------------------------------------------------

    #[test]
    fn suggestions_are_distinct_library_titles() {
        let body = r#"{"data":{"mangas":{"nodes":[{"title":"Beta"},{"title":"beta"},{"title":"Beta Two"},{"title":""}]}}}"#;
        let host = FakeHost::configured().graphql(&["query Suggest"], body);
        let found = suggestions(&host, " be ");
        let queries: Vec<&str> = found.iter().map(|s| s.query.as_str()).collect();
        assert_eq!(queries, ["Beta", "Beta Two"]);
        assert_eq!(host.graphql_bodies()[0]["variables"]["q"], "be");
        ito_rs::controls::validate_suggestions(&found).unwrap();
    }

    #[test]
    fn suggestions_are_capped_and_bounded() {
        let nodes: Vec<String> = (0..40)
            .map(|n| format!(r#"{{"title":"Title {n}"}}"#))
            .collect();
        let body = format!(
            r#"{{"data":{{"mangas":{{"nodes":[{}]}}}}}}"#,
            nodes.join(",")
        );
        let host = FakeHost::configured().graphql(&["query Suggest"], body);
        let found = suggestions(&host, "title");
        assert_eq!(found.len(), 20);
        let long = format!(
            r#"{{"data":{{"mangas":{{"nodes":[{{"title":"{}"}}]}}}}}}"#,
            "x".repeat(300)
        );
        let host = FakeHost::configured().graphql(&["query Suggest"], long);
        assert!(suggestions(&host, "xx").is_empty());
    }

    #[test]
    fn a_short_query_asks_nothing_and_failures_are_empty() {
        let host = FakeHost::configured();
        assert!(suggestions(&host, "").is_empty());
        assert!(suggestions(&host, " a ").is_empty());
        assert!(host.requests().is_empty());

        let failing =
            FakeHost::configured().fail(crate::host::Method::Post, GRAPHQL, &["query Suggest"]);
        assert!(suggestions(&failing, "beta").is_empty());
        assert!(
            suggestions(&FakeHost::new(), "beta").is_empty(),
            "not configured"
        );
        let erroring = FakeHost::configured().graphql(&["query Suggest"], fixtures::ERR_VALIDATION);
        assert!(suggestions(&erroring, "beta").is_empty());
    }

    #[test]
    fn four_real_mangadex_language_sources_merge_one_title_at_a_time() {
        const FOUR: [&str; 4] = [
            "2499283573021220255",
            "6400665728063187402",
            "4505830566611664829",
            "5098537545549490547",
        ];
        let host = FakeHost::configured()
            .setting("pinned_sources", &format!("[\"{}\"]", FOUR.join("\",\"")))
            .graphql(&["query SourcesById"], fixtures::SOURCES_ALL)
            .graphql(&["mutation Browse"], fixtures::BATCH_SEARCH);
        let page = search(&host, "berserk", 1, &[scope("global")]).unwrap();

        let recorded: Vec<Value> =
            serde_json::from_str(fixtures::BATCH_SEARCH).expect("the capture is an array");
        let first_of = |element: usize| -> String {
            recorded[element]["data"]["fetchSourceManga"]["mangas"][0]["title"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let head: Vec<&str> = page.entries[..4].iter().map(|m| m.title.as_str()).collect();
        assert_eq!(head, [first_of(0), first_of(1), first_of(2), first_of(3)]);
        assert_eq!(
            page.entries.len(),
            80,
            "four sources of twenty distinct titles"
        );
        assert!(page.has_next_page);
        let request = &host.graphql_bodies()[1];
        assert_eq!(request.as_array().map(Vec::len), Some(4), "one array POST");
    }
}
