//! A source's filter list as search controls, and the controls' values back as the
//! `FilterChangeInput` list `fetchSourceManga` takes.
//!
//! A source's filters are a positional tree: a change names a filter by its index, and a
//! change inside a group names the group's index and, in `groupChange`, the child's. Positions
//! are runtime data and are never assumed. A control's id carries its path of positions and a
//! fingerprint of what stood there, so a search can tell that the source's filters changed
//! since the form was built and fail instead of applying a value to the wrong filter.
//!
//! | Source filter | Control |
//! |---|---|
//! | text | text |
//! | check box | toggle |
//! | tri-state | select: ignore, include, exclude |
//! | select | select, the option's index as its value |
//! | sort | select, `<index>:a` / `<index>:d` |
//! | group of check boxes | one multi-select |
//! | group of tri-states | two multi-selects, include and exclude; a child in both is excluded |
//! | anything else in a group, a nested group | one control per child, titled `<group> · <name>` |

use std::collections::{HashMap, HashSet};

use ito_rs::controls::{ChoiceOption, Control, ControlKind, ControlValue, OptionSource};
use serde_json::{Value, json};

use crate::dto::{FilterNode, SortState, TriState};
use crate::error::{Failure, Result};
use crate::keys::{SourceId, short_fingerprint};

/// The most filter controls one source adds to the search form.
pub const MAX_SOURCE_CONTROLS: usize = 28;
/// The most options a select or multi-select may have inline.
const MAX_OPTIONS: usize = 256;
/// The longest control or option title, in bytes (the SDK's limit).
const MAX_TITLE_BYTES: usize = 256;

/// The id of the control that picks where to search.
pub const SCOPE: &str = "scope";

/// The scope value that shows a source's controls.
pub fn scope_value(source: &SourceId) -> String {
    format!("s:{source}")
}

/// The prefix of every control id of a source.
pub fn control_prefix(source: &SourceId) -> String {
    format!("f.{source}.")
}

/// A child of a group and the state it starts in.
#[derive(Debug, Clone)]
struct Child<T> {
    position: i32,
    initial: T,
}

/// One filter of the form and how its control values become changes.
#[derive(Debug, Clone)]
enum Unit {
    CheckBox {
        control: Control,
        path: Vec<i32>,
        initial: bool,
    },
    TriState {
        control: Control,
        path: Vec<i32>,
        initial: TriState,
    },
    Text {
        control: Control,
        path: Vec<i32>,
        initial: String,
    },
    Select {
        control: Control,
        path: Vec<i32>,
        initial: i32,
        len: usize,
    },
    Sort {
        control: Control,
        path: Vec<i32>,
        initial: SortState,
        len: usize,
    },
    Checks {
        control: Control,
        path: Vec<i32>,
        children: Vec<Child<bool>>,
    },
    Tris {
        include: Control,
        exclude: Control,
        path: Vec<i32>,
        children: Vec<Child<TriState>>,
    },
}

impl Unit {
    fn controls(&self) -> Vec<&Control> {
        match self {
            Unit::CheckBox { control, .. }
            | Unit::TriState { control, .. }
            | Unit::Text { control, .. }
            | Unit::Select { control, .. }
            | Unit::Sort { control, .. }
            | Unit::Checks { control, .. } => vec![control],
            Unit::Tris {
                include, exclude, ..
            } => vec![include, exclude],
        }
    }
}

/// The search controls of one source.
#[derive(Debug, Clone)]
pub struct FilterForm {
    units: Vec<Unit>,
}

impl FilterForm {
    /// Builds the controls for a source's filter list. A filter that cannot be a control
    /// (too many options, nothing to choose) is left out, and the form stops at
    /// [`MAX_SOURCE_CONTROLS`].
    pub fn build(source: &SourceId, filters: &[FilterNode]) -> Self {
        let mut builder = Builder {
            source,
            units: Vec::new(),
            controls: 0,
        };
        for (position, filter) in filters.iter().enumerate() {
            builder.top(index(position), filter);
        }
        Self {
            units: builder.units,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }

    /// Every control, in document order.
    pub fn controls(&self) -> impl Iterator<Item = &Control> {
        self.units.iter().flat_map(Unit::controls)
    }

    /// How many controls and inline options the form adds.
    pub fn cost(&self) -> (usize, usize) {
        let mut controls = 0;
        let mut options = 0;
        for control in self.controls() {
            controls += 1;
            options += match &control.kind {
                ControlKind::Select(select) => option_count(&select.options),
                ControlKind::MultiSelect(select) => option_count(&select.options),
                _ => 0,
            };
        }
        (controls, options)
    }

    /// Each control's id and its default value as the host sends it back.
    pub fn defaults(&self) -> Vec<(String, String)> {
        self.controls()
            .filter_map(|control| {
                let value = control.kind.default_value()?;
                Some((control.id.clone(), value.canonical()))
            })
            .collect()
    }

    /// Whether every supplied control is one of the form's. A control the form does not have
    /// was made for filters the source no longer has.
    ///
    /// # Errors
    /// [`Failure::FiltersChanged`] for a control the form lacks.
    pub fn check<'a>(&self, supplied: impl IntoIterator<Item = &'a str>) -> Result<()> {
        let known: HashSet<&str> = self.controls().map(|control| control.id.as_str()).collect();
        if supplied.into_iter().all(|id| known.contains(id)) {
            Ok(())
        } else {
            Err(Failure::FiltersChanged)
        }
    }

    /// The `FilterChangeInput` list for the supplied control values: one entry per changed
    /// leaf, none for a filter at its default. A control without a supplied value is at its
    /// default.
    ///
    /// # Errors
    /// [`Failure::FiltersChanged`] when a value names an option the filter does not have.
    pub fn changes(&self, values: &HashMap<String, ControlValue>) -> Result<Vec<Value>> {
        let mut changes = Vec::new();
        for unit in &self.units {
            match unit {
                Unit::CheckBox {
                    control,
                    path,
                    initial,
                } => {
                    if let Some(ControlValue::Toggle(value)) = values.get(&control.id)
                        && value != initial
                    {
                        changes.push(leaf(path, json!({ "checkBoxState": value })));
                    }
                }
                Unit::TriState {
                    control,
                    path,
                    initial,
                } => {
                    if let Some(value) = selected(values, &control.id) {
                        let state = parse_tri_state(value)?;
                        if state != *initial {
                            changes.push(leaf(path, json!({ "triState": state.wire() })));
                        }
                    }
                }
                Unit::Text {
                    control,
                    path,
                    initial,
                } => {
                    if let Some(ControlValue::Text(value)) = values.get(&control.id)
                        && value != initial
                    {
                        changes.push(leaf(path, json!({ "textState": value })));
                    }
                }
                Unit::Select {
                    control,
                    path,
                    initial,
                    len,
                } => {
                    if let Some(value) = selected(values, &control.id) {
                        let index: i32 = value.parse().map_err(|_| Failure::FiltersChanged)?;
                        if usize::try_from(index).is_ok_and(|index| index >= *len) || index < 0 {
                            return Err(Failure::FiltersChanged);
                        }
                        if index != *initial {
                            changes.push(leaf(path, json!({ "selectState": index })));
                        }
                    }
                }
                Unit::Sort {
                    control,
                    path,
                    initial,
                    len,
                } => {
                    if let Some(value) = selected(values, &control.id) {
                        let (index, ascending) = parse_sort(value, *len)?;
                        if (index, ascending) != (initial.index, initial.ascending) {
                            changes.push(leaf(
                                path,
                                json!({ "sortState": { "index": index, "ascending": ascending } }),
                            ));
                        }
                    }
                }
                Unit::Checks {
                    control,
                    path,
                    children,
                } => {
                    // Without a value the control is at its default, which changes nothing.
                    let Some(chosen) =
                        positions(values, &control.id, children.iter().map(|c| c.position))?
                    else {
                        continue;
                    };
                    for child in children {
                        let wanted = chosen.contains(&child.position);
                        if wanted != child.initial {
                            changes.push(child_change(
                                path,
                                child.position,
                                json!({ "checkBoxState": wanted }),
                            ));
                        }
                    }
                }
                Unit::Tris {
                    include,
                    exclude,
                    path,
                    children,
                } => {
                    let known = || children.iter().map(|c| c.position);
                    let starting = |state: TriState| -> HashSet<i32> {
                        children
                            .iter()
                            .filter(|child| child.initial == state)
                            .map(|child| child.position)
                            .collect()
                    };
                    let included = positions(values, &include.id, known())?
                        .unwrap_or_else(|| starting(TriState::Include));
                    let excluded = positions(values, &exclude.id, known())?
                        .unwrap_or_else(|| starting(TriState::Exclude));
                    for child in children {
                        let wanted = if excluded.contains(&child.position) {
                            TriState::Exclude
                        } else if included.contains(&child.position) {
                            TriState::Include
                        } else {
                            TriState::Ignore
                        };
                        if wanted != child.initial {
                            changes.push(child_change(
                                path,
                                child.position,
                                json!({ "triState": wanted.wire() }),
                            ));
                        }
                    }
                }
            }
        }
        Ok(changes)
    }
}

fn index(position: usize) -> i32 {
    i32::try_from(position).unwrap_or(i32::MAX)
}

fn option_count(source: &OptionSource) -> usize {
    match source {
        OptionSource::Inline(options) => options.len(),
        OptionSource::Catalog(_) => 0,
    }
}

/// The value of a select control the host sent, if it sent one.
fn selected<'a>(values: &'a HashMap<String, ControlValue>, id: &str) -> Option<&'a str> {
    match values.get(id) {
        Some(ControlValue::Select(Some(value))) => Some(value.as_str()),
        _ => None,
    }
}

fn parse_tri_state(value: &str) -> Result<TriState> {
    match value {
        "ignore" => Ok(TriState::Ignore),
        "include" => Ok(TriState::Include),
        "exclude" => Ok(TriState::Exclude),
        _ => Err(Failure::FiltersChanged),
    }
}

fn parse_sort(value: &str, len: usize) -> Result<(i32, bool)> {
    let (index, direction) = value.split_once(':').ok_or(Failure::FiltersChanged)?;
    let index: i32 = index.parse().map_err(|_| Failure::FiltersChanged)?;
    let ascending = match direction {
        "a" => true,
        "d" => false,
        _ => return Err(Failure::FiltersChanged),
    };
    if usize::try_from(index).is_ok_and(|index| index < len) {
        Ok((index, ascending))
    } else {
        Err(Failure::FiltersChanged)
    }
}

/// The child positions a multi-select holds, all of which must be among `known`; `None` when
/// the request carries no value for the control.
fn positions(
    values: &HashMap<String, ControlValue>,
    id: &str,
    known: impl Iterator<Item = i32>,
) -> Result<Option<HashSet<i32>>> {
    let Some(ControlValue::MultiSelect(chosen)) = values.get(id) else {
        return Ok(None);
    };
    let known: HashSet<i32> = known.collect();
    chosen
        .iter()
        .map(|value| {
            value
                .parse::<i32>()
                .ok()
                .filter(|position| known.contains(position))
                .ok_or(Failure::FiltersChanged)
        })
        .collect::<Result<HashSet<i32>>>()
        .map(Some)
}

/// A change to the filter at `path`: nested in a `groupChange` per group above it.
fn leaf(path: &[i32], state: Value) -> Value {
    let (last, groups) = path.split_last().expect("a filter has a position");
    let mut change = json!({ "position": last });
    if let (Some(object), Value::Object(extra)) = (change.as_object_mut(), state) {
        object.extend(extra);
    }
    for group in groups.iter().rev() {
        change = json!({ "position": group, "groupChange": change });
    }
    change
}

/// A change to one child of the group at `path`.
fn child_change(path: &[i32], child: i32, state: Value) -> Value {
    let mut full = path.to_vec();
    full.push(child);
    leaf(&full, state)
}

/// A title or label fit for a control: no control characters, not empty, within the limit.
fn clean(text: &str, fallback: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = flat.trim();
    if flat.is_empty() {
        return fallback.to_owned();
    }
    crate::mapping::truncate(flat, MAX_TITLE_BYTES).to_owned()
}

struct Builder<'a> {
    source: &'a SourceId,
    units: Vec<Unit>,
    controls: usize,
}

/// Whether a node is a header or a separator: shown by the source, never a value.
fn is_decoration(node: &FilterNode) -> bool {
    matches!(
        node,
        FilterNode::HeaderFilter | FilterNode::SeparatorFilter | FilterNode::Other
    )
}

impl Builder<'_> {
    fn top(&mut self, position: i32, node: &FilterNode) {
        match node {
            FilterNode::GroupFilter { name, filters } => {
                self.group(&[position], &[clean(name, "Group")], filters);
            }
            leaf if !is_decoration(leaf) => self.leaf(&[position], &[], leaf),
            _ => {}
        }
    }

    fn group(&mut self, path: &[i32], titles: &[String], children: &[FilterNode]) {
        let real: Vec<(i32, &FilterNode)> = children
            .iter()
            .enumerate()
            .filter(|(_, child)| !is_decoration(child))
            .map(|(position, child)| (index(position), child))
            .collect();
        if real.is_empty() {
            return;
        }
        if real
            .iter()
            .all(|(_, child)| matches!(child, FilterNode::CheckBoxFilter { .. }))
        {
            self.check_group(path, titles, &real);
        } else if real
            .iter()
            .all(|(_, child)| matches!(child, FilterNode::TriStateFilter { .. }))
        {
            self.tri_group(path, titles, &real);
        } else {
            for (position, child) in real {
                let mut child_path = path.to_vec();
                child_path.push(position);
                match child {
                    FilterNode::GroupFilter { name, filters } => {
                        let mut child_titles = titles.to_vec();
                        child_titles.push(clean(name, "Group"));
                        self.group(&child_path, &child_titles, filters);
                    }
                    other => self.leaf(&child_path, titles, other),
                }
            }
        }
    }

    fn id(&self, path: &[i32], role: char, fingerprint: &[&str]) -> String {
        let path: Vec<String> = path.iter().map(i32::to_string).collect();
        format!(
            "f.{}.{}.{role}.{}",
            self.source,
            path.join("_"),
            short_fingerprint(fingerprint)
        )
    }

    /// Whether `count` more controls still fit the source's budget.
    fn room(&self, count: usize) -> bool {
        self.controls + count <= MAX_SOURCE_CONTROLS
    }

    fn push(&mut self, unit: Unit) {
        self.controls += unit.controls().len();
        self.units.push(unit);
    }

    fn visible(&self, control: Control) -> Control {
        control.visible_when(SCOPE, vec![scope_value(self.source)])
    }

    fn check_group(&mut self, path: &[i32], titles: &[String], real: &[(i32, &FilterNode)]) {
        if real.len() > MAX_OPTIONS || !self.room(1) {
            return;
        }
        let mut names = Vec::new();
        let mut options = Vec::new();
        let mut children = Vec::new();
        for (position, child) in real {
            if let FilterNode::CheckBoxFilter { name, initial } = child {
                names.push(name.as_str());
                options.push(ChoiceOption::new(
                    position.to_string(),
                    clean(name, &format!("Option {position}")),
                ));
                children.push(Child {
                    position: *position,
                    initial: *initial,
                });
            }
        }
        let title = titles.join(" · ");
        let mut fingerprint = vec!["checks", title.as_str()];
        fingerprint.extend(names);
        let defaults = children
            .iter()
            .filter(|child| child.initial)
            .map(|child| child.position.to_string())
            .collect();
        let control = self.visible(Control::multi_select(
            self.id(path, 'v', &fingerprint),
            title.as_str(),
            OptionSource::inline(options),
            defaults,
        ));
        self.push(Unit::Checks {
            control,
            path: path.to_vec(),
            children,
        });
    }

    fn tri_group(&mut self, path: &[i32], titles: &[String], real: &[(i32, &FilterNode)]) {
        if real.len() > MAX_OPTIONS || !self.room(2) {
            return;
        }
        let mut names = Vec::new();
        let mut options = Vec::new();
        let mut children = Vec::new();
        for (position, child) in real {
            if let FilterNode::TriStateFilter { name, initial } = child {
                names.push(name.as_str());
                options.push(ChoiceOption::new(
                    position.to_string(),
                    clean(name, &format!("Option {position}")),
                ));
                children.push(Child {
                    position: *position,
                    initial: *initial,
                });
            }
        }
        let title = titles.join(" · ");
        let mut fingerprint = vec!["tris", title.as_str()];
        fingerprint.extend(names);
        let chosen = |state: TriState| -> Vec<String> {
            children
                .iter()
                .filter(|child| child.initial == state)
                .map(|child| child.position.to_string())
                .collect()
        };
        let mut include = Control::multi_select(
            self.id(path, 'i', &fingerprint),
            clean(&format!("Include {title}"), "Include"),
            OptionSource::inline(options.clone()),
            chosen(TriState::Include),
        );
        include.summary = Some("A title chosen here and under Exclude is excluded.".to_owned());
        let exclude = Control::multi_select(
            self.id(path, 'x', &fingerprint),
            clean(&format!("Exclude {title}"), "Exclude"),
            OptionSource::inline(options),
            chosen(TriState::Exclude),
        );
        let (include, exclude) = (self.visible(include), self.visible(exclude));
        self.push(Unit::Tris {
            include,
            exclude,
            path: path.to_vec(),
            children,
        });
    }

    fn leaf(&mut self, path: &[i32], titles: &[String], node: &FilterNode) {
        if !self.room(1) {
            return;
        }
        let title = |name: &str| -> String {
            let mut parts = titles.to_vec();
            parts.push(clean(name, "Filter"));
            parts.join(" · ")
        };
        match node {
            FilterNode::CheckBoxFilter { name, initial } => {
                let control = self.visible(Control::toggle(
                    self.id(path, 'v', &["checkbox", name]),
                    title(name),
                    *initial,
                ));
                self.push(Unit::CheckBox {
                    control,
                    path: path.to_vec(),
                    initial: *initial,
                });
            }
            FilterNode::TriStateFilter { name, initial } => {
                let options = [
                    (TriState::Ignore, "Ignore"),
                    (TriState::Include, "Include"),
                    (TriState::Exclude, "Exclude"),
                ]
                .iter()
                .map(|(state, label)| ChoiceOption::new(tri_value(*state), *label))
                .collect();
                let control = self.visible(Control::select(
                    self.id(path, 'v', &["tristate", name]),
                    title(name),
                    OptionSource::inline(options),
                    Some(tri_value(*initial).to_owned()),
                ));
                self.push(Unit::TriState {
                    control,
                    path: path.to_vec(),
                    initial: *initial,
                });
            }
            FilterNode::TextFilter { name, initial } => {
                let initial = initial.clone().unwrap_or_default();
                let control = self.visible(Control::text(
                    self.id(path, 'v', &["text", name]),
                    title(name),
                    initial.as_str(),
                ));
                self.push(Unit::Text {
                    control,
                    path: path.to_vec(),
                    initial,
                });
            }
            FilterNode::SelectFilter {
                name,
                initial,
                values,
            } => {
                if values.is_empty() || values.len() > MAX_OPTIONS {
                    return;
                }
                let initial = initial
                    .filter(|index| usize::try_from(*index).is_ok_and(|index| index < values.len()))
                    .unwrap_or(0);
                let options = values
                    .iter()
                    .enumerate()
                    .map(|(position, value)| {
                        ChoiceOption::new(
                            position.to_string(),
                            clean(value, &format!("Option {position}")),
                        )
                    })
                    .collect();
                let mut fingerprint = vec!["select", name.as_str()];
                fingerprint.extend(values.iter().map(String::as_str));
                let control = self.visible(Control::select(
                    self.id(path, 'v', &fingerprint),
                    title(name),
                    OptionSource::inline(options),
                    Some(initial.to_string()),
                ));
                self.push(Unit::Select {
                    control,
                    path: path.to_vec(),
                    initial,
                    len: values.len(),
                });
            }
            FilterNode::SortFilter {
                name,
                initial,
                values,
            } => {
                if values.is_empty() || values.len() * 2 > MAX_OPTIONS {
                    return;
                }
                let initial = initial
                    .filter(|state| {
                        usize::try_from(state.index).is_ok_and(|index| index < values.len())
                    })
                    .unwrap_or(SortState {
                        index: 0,
                        ascending: true,
                    });
                let mut options = Vec::new();
                for (position, value) in values.iter().enumerate() {
                    let label = clean(value, &format!("Option {position}"));
                    options.push(ChoiceOption::new(
                        format!("{position}:a"),
                        format!("{label} (ascending)"),
                    ));
                    options.push(ChoiceOption::new(
                        format!("{position}:d"),
                        format!("{label} (descending)"),
                    ));
                }
                let mut fingerprint = vec!["sort", name.as_str()];
                fingerprint.extend(values.iter().map(String::as_str));
                let control = self.visible(Control::select(
                    self.id(path, 'v', &fingerprint),
                    title(name),
                    OptionSource::inline(options),
                    Some(format!(
                        "{}:{}",
                        initial.index,
                        if initial.ascending { 'a' } else { 'd' }
                    )),
                ));
                self.push(Unit::Sort {
                    control,
                    path: path.to_vec(),
                    initial,
                    len: values.len(),
                });
            }
            FilterNode::GroupFilter { .. }
            | FilterNode::HeaderFilter
            | FilterNode::SeparatorFilter
            | FilterNode::Other => {}
        }
    }
}

fn tri_value(state: TriState) -> &'static str {
    match state {
        TriState::Ignore => "ignore",
        TriState::Include => "include",
        TriState::Exclude => "exclude",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::FiltersData;
    use crate::testing::fixtures;
    use ito_rs::controls::SearchCapabilities;
    use serde::Deserialize;

    const MANGADEX: &str = "2499283573021220255";

    fn source() -> SourceId {
        SourceId::parse(MANGADEX).unwrap()
    }

    fn mangadex_filters() -> Vec<FilterNode> {
        #[derive(Deserialize)]
        struct Envelope {
            data: FiltersData,
        }
        let envelope: Envelope = serde_json::from_str(fixtures::FILTERS_MD).unwrap();
        envelope
            .data
            .sources
            .nodes
            .into_iter()
            .next()
            .unwrap()
            .filters
    }

    fn mangadex() -> FilterForm {
        FilterForm::build(&source(), &mangadex_filters())
    }

    /// The id of the control made for the filter at `path` with `role`.
    fn id(form: &FilterForm, path: &str, role: char) -> String {
        let prefix = format!("f.{MANGADEX}.{path}.{role}.");
        form.controls()
            .find(|control| control.id.starts_with(&prefix))
            .unwrap_or_else(|| panic!("no control at {path}/{role}"))
            .id
            .clone()
    }

    fn values(entries: &[(String, ControlValue)]) -> HashMap<String, ControlValue> {
        entries.iter().cloned().collect()
    }

    fn select(value: &str) -> ControlValue {
        ControlValue::Select(Some(value.to_owned()))
    }

    fn multi(values: &[&str]) -> ControlValue {
        ControlValue::MultiSelect(values.iter().map(|v| (*v).to_owned()).collect())
    }

    #[test]
    fn the_mangadex_filters_fit_the_search_form_budget() {
        let form = mangadex();
        let (controls, options) = form.cost();
        assert_eq!(
            controls, 18,
            "text, toggle, 4 groups, sort, select, 2 selects, 4 tri groups x 2"
        );
        assert!(controls <= MAX_SOURCE_CONTROLS);
        assert!(options <= 600, "{options}");
        let mut seen = HashSet::new();
        for control in form.controls() {
            assert!(control.id.len() <= 64, "{}", control.id);
            assert!(seen.insert(control.id.clone()), "duplicate {}", control.id);
            assert_eq!(control.visible_when.len(), 1);
            assert_eq!(control.visible_when[0].control, SCOPE);
            assert_eq!(control.visible_when[0].any_of, [format!("s:{MANGADEX}")]);
        }
    }

    #[test]
    fn the_mangadex_controls_pass_the_sdk_validation_inside_a_form() {
        use ito_rs::controls::{ControlSection, validate_capabilities};
        let form = mangadex();
        let mut section = ControlSection::new("src-0", "MangaDex");
        for control in form.controls() {
            section = section.control(control.clone());
        }
        let scope = ControlSection::new("where", "Where").control(Control::select(
            SCOPE,
            "Search in",
            OptionSource::inline(vec![
                ChoiceOption::new("library", "Library"),
                ChoiceOption::new(format!("s:{MANGADEX}"), "MangaDex"),
            ]),
            Some("library".to_owned()),
        ));
        let capabilities = SearchCapabilities {
            flags: SearchCapabilities::BROWSE,
            sort: None,
            sections: vec![scope, section],
        };
        validate_capabilities(&capabilities).expect("the SDK accepts the form");
    }

    #[test]
    fn defaults_come_from_the_filters_defaults() {
        let form = mangadex();
        let defaults: HashMap<String, String> = form.defaults().into_iter().collect();
        // Content rating pre-selects Safe, Suggestive and Erotica.
        assert_eq!(defaults[&id(&form, "3", 'v')], r#"["0","1","2"]"#);
        // Original language and demographics start empty.
        assert_eq!(defaults[&id(&form, "2", 'v')], "[]");
        // Sort starts at "Relevance" descending.
        assert_eq!(defaults[&id(&form, "6", 'v')], "5:d");
        // Created within: Any.
        assert_eq!(defaults[&id(&form, "7", 'v')], "0");
        // Tags mode: And for included, Or for excluded.
        assert_eq!(defaults[&id(&form, "8_0", 'v')], "0");
        assert_eq!(defaults[&id(&form, "8_1", 'v')], "1");
        assert_eq!(defaults[&id(&form, "1", 'v')], "false");
        assert_eq!(defaults[&id(&form, "0", 'v')], "");
        assert_eq!(defaults[&id(&form, "11", 'i')], "[]");
    }

    #[test]
    fn a_form_at_its_defaults_changes_nothing() {
        let form = mangadex();
        assert_eq!(form.changes(&HashMap::new()).unwrap(), Vec::<Value>::new());
        let at_defaults: HashMap<String, ControlValue> = form
            .controls()
            .filter_map(|control| Some((control.id.clone(), control.kind.default_value()?)))
            .collect();
        assert_eq!(form.changes(&at_defaults).unwrap(), Vec::<Value>::new());
    }

    #[test]
    fn the_verified_examples_round_trip_to_the_servers_wire_format() {
        let form = mangadex();
        let cases: Vec<(Vec<(String, ControlValue)>, Value)> = vec![
            // TextFilter
            (
                vec![(id(&form, "0", 'v'), ControlValue::Text("oda".into()))],
                json!([{ "position": 0, "textState": "oda" }]),
            ),
            // CheckBoxFilter
            (
                vec![(id(&form, "1", 'v'), ControlValue::Toggle(true))],
                json!([{ "position": 1, "checkBoxState": true }]),
            ),
            // Group (Status) -> child "Completed"
            (
                vec![(id(&form, "5", 'v'), multi(&["1"]))],
                json!([{ "position": 5, "groupChange": { "position": 1, "checkBoxState": true } }]),
            ),
            // SortFilter: "Number of follows" descending
            (
                vec![(id(&form, "6", 'v'), select("2:d"))],
                json!([{ "position": 6, "sortState": { "index": 2, "ascending": false } }]),
            ),
            // SelectFilter: "Week"
            (
                vec![(id(&form, "7", 'v'), select("2"))],
                json!([{ "position": 7, "selectState": 2 }]),
            ),
            // Select nested in a group: Included tags mode = "Or"
            (
                vec![(id(&form, "8_0", 'v'), select("1"))],
                json!([{ "position": 8, "groupChange": { "position": 0, "selectState": 1 } }]),
            ),
            // TriState nested: Genre/Comedy include
            (
                vec![(id(&form, "11", 'i'), multi(&["3"]))],
                json!([{ "position": 11, "groupChange": { "position": 3, "triState": "INCLUDE" } }]),
            ),
            // TriState nested: Content/Gore exclude
            (
                vec![(id(&form, "9", 'x'), multi(&["0"]))],
                json!([{ "position": 9, "groupChange": { "position": 0, "triState": "EXCLUDE" } }]),
            ),
        ];
        for (entries, expected) in cases {
            assert_eq!(
                Value::Array(form.changes(&values(&entries)).unwrap()),
                expected
            );
        }
    }

    #[test]
    fn several_children_of_one_group_repeat_the_groups_position() {
        let form = mangadex();
        let changes = form
            .changes(&values(&[(id(&form, "2", 'v'), multi(&["0", "2"]))]))
            .unwrap();
        assert_eq!(
            Value::Array(changes),
            json!([
                { "position": 2, "groupChange": { "position": 0, "checkBoxState": true } },
                { "position": 2, "groupChange": { "position": 2, "checkBoxState": true } },
            ])
        );
    }

    #[test]
    fn deselecting_a_default_on_child_sends_false() {
        let form = mangadex();
        // Content rating defaults to Safe, Suggestive, Erotica; keep only Safe and add Pornographic.
        let changes = form
            .changes(&values(&[(id(&form, "3", 'v'), multi(&["0", "3"]))]))
            .unwrap();
        assert_eq!(
            Value::Array(changes),
            json!([
                { "position": 3, "groupChange": { "position": 1, "checkBoxState": false } },
                { "position": 3, "groupChange": { "position": 2, "checkBoxState": false } },
                { "position": 3, "groupChange": { "position": 3, "checkBoxState": true } },
            ])
        );
    }

    #[test]
    fn a_tri_state_child_in_both_lists_is_excluded() {
        let form = mangadex();
        let changes = form
            .changes(&values(&[
                (id(&form, "11", 'i'), multi(&["3", "0"])),
                (id(&form, "11", 'x'), multi(&["3"])),
            ]))
            .unwrap();
        assert_eq!(
            Value::Array(changes),
            json!([
                { "position": 11, "groupChange": { "position": 0, "triState": "INCLUDE" } },
                { "position": 11, "groupChange": { "position": 3, "triState": "EXCLUDE" } },
            ])
        );
    }

    #[test]
    fn a_changed_filter_is_found_even_among_defaults() {
        let form = mangadex();
        let mut all: HashMap<String, ControlValue> = form
            .controls()
            .filter_map(|control| Some((control.id.clone(), control.kind.default_value()?)))
            .collect();
        all.insert(id(&form, "1", 'v'), ControlValue::Toggle(true));
        assert_eq!(
            Value::Array(form.changes(&all).unwrap()),
            json!([{ "position": 1, "checkBoxState": true }])
        );
    }

    #[test]
    fn a_value_for_an_option_the_filter_does_not_have_is_refused() {
        let form = mangadex();
        for (path, role, value) in [
            ("2", 'v', multi(&["9"])),
            ("2", 'v', multi(&["x"])),
            ("6", 'v', select("99:a")),
            ("6", 'v', select("2:x")),
            ("6", 'v', select("2")),
            ("7", 'v', select("99")),
            ("7", 'v', select("-1")),
            ("11", 'i', multi(&["99"])),
        ] {
            let outcome = form.changes(&values(&[(id(&form, path, role), value.clone())]));
            assert!(
                matches!(outcome, Err(Failure::FiltersChanged)),
                "{path} {value:?}"
            );
        }
    }

    #[test]
    fn a_control_from_a_different_filter_list_is_refused() {
        let form = mangadex();
        let own = id(&form, "1", 'v');
        assert!(form.check([own.as_str()]).is_ok());
        // Same path, different fingerprint: the filter that stood there was replaced.
        let stale = own
            .rsplit_once('.')
            .map(|(head, _)| format!("{head}.zzzz"))
            .unwrap();
        assert!(matches!(
            form.check([stale.as_str()]),
            Err(Failure::FiltersChanged)
        ));
        assert!(matches!(
            form.check([format!("f.{MANGADEX}.99.v.0000").as_str()]),
            Err(Failure::FiltersChanged)
        ));
    }

    #[test]
    fn reordered_options_change_the_control_id() {
        let mut filters = mangadex_filters();
        let before = FilterForm::build(&source(), &filters);
        if let FilterNode::SelectFilter { values, .. } = &mut filters[7] {
            values.swap(1, 2);
        } else {
            panic!("filter 7 is a select");
        }
        let after = FilterForm::build(&source(), &filters);
        assert_ne!(id(&before, "7", 'v'), id(&after, "7", 'v'));
    }

    #[test]
    fn nested_groups_are_flattened_with_their_path_kept() {
        let filters: Vec<FilterNode> = serde_json::from_str(
            r#"[
              {"__typename":"HeaderFilter","name":"Tags"},
              {"__typename":"GroupFilter","name":"Outer","filters":[
                {"__typename":"SeparatorFilter","name":""},
                {"__typename":"TextFilter","name":"Note","textDefault":""},
                {"__typename":"GroupFilter","name":"Inner","filters":[
                  {"__typename":"CheckBoxFilter","name":"A","default":false},
                  {"__typename":"CheckBoxFilter","name":"B","default":true}
                ]}
              ]}
            ]"#,
        )
        .unwrap();
        let source = SourceId::parse("77").unwrap();
        let form = FilterForm::build(&source, &filters);
        let titles: Vec<&str> = form.controls().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Outer · Note", "Outer · Inner"]);
        let ids: Vec<&str> = form.controls().map(|c| c.id.as_str()).collect();
        assert!(ids[0].starts_with("f.77.1_1.v."), "{}", ids[0]);
        assert!(ids[1].starts_with("f.77.1_2.v."), "{}", ids[1]);

        let changes = form
            .changes(&values(&[
                (ids[0].to_owned(), ControlValue::Text("hello".into())),
                (ids[1].to_owned(), multi(&["0"])),
            ]))
            .unwrap();
        assert_eq!(
            Value::Array(changes),
            json!([
                { "position": 1, "groupChange": { "position": 1, "textState": "hello" } },
                { "position": 1, "groupChange": { "position": 2, "groupChange": { "position": 0, "checkBoxState": true } } },
                { "position": 1, "groupChange": { "position": 2, "groupChange": { "position": 1, "checkBoxState": false } } },
            ])
        );
    }

    #[test]
    fn the_local_sources_single_sort_filter_becomes_one_select() {
        #[derive(Deserialize)]
        struct Envelope {
            data: FiltersData,
        }
        let envelope: Envelope = serde_json::from_str(fixtures::FILTERS_LOCAL).unwrap();
        let filters = envelope
            .data
            .sources
            .nodes
            .into_iter()
            .next()
            .unwrap()
            .filters;
        let form = FilterForm::build(&SourceId::parse("0").unwrap(), &filters);
        let controls: Vec<&Control> = form.controls().collect();
        assert_eq!(controls.len(), 1);
        let ControlKind::Select(select) = &controls[0].kind else {
            panic!("a select");
        };
        assert_eq!(select.default_value.as_deref(), Some("0:a"));
        let changes = form
            .changes(&values(&[(controls[0].id.clone(), select_value("0:d"))]))
            .unwrap();
        assert_eq!(
            Value::Array(changes),
            json!([{ "position": 0, "sortState": { "index": 0, "ascending": false } }])
        );
    }

    fn select_value(value: &str) -> ControlValue {
        select(value)
    }

    #[test]
    fn filters_that_cannot_be_controls_are_left_out() {
        let many: Vec<String> = (0..300).map(|n| format!("Option {n}")).collect();
        let filters = vec![
            FilterNode::SelectFilter {
                name: "Too many".into(),
                initial: None,
                values: many,
            },
            FilterNode::SelectFilter {
                name: "None".into(),
                initial: None,
                values: Vec::new(),
            },
            FilterNode::GroupFilter {
                name: "Empty".into(),
                filters: vec![FilterNode::HeaderFilter],
            },
            FilterNode::HeaderFilter,
            FilterNode::Other,
            FilterNode::TextFilter {
                name: "Kept".into(),
                initial: Some("x".into()),
            },
        ];
        let form = FilterForm::build(&SourceId::parse("5").unwrap(), &filters);
        let titles: Vec<&str> = form.controls().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Kept"]);
    }

    #[test]
    fn a_source_with_too_many_filters_stops_at_the_cap() {
        let filters: Vec<FilterNode> = (0..60)
            .map(|n| FilterNode::TextFilter {
                name: format!("Text {n}"),
                initial: None,
            })
            .collect();
        let form = FilterForm::build(&SourceId::parse("5").unwrap(), &filters);
        assert_eq!(form.controls().count(), MAX_SOURCE_CONTROLS);
    }

    #[test]
    fn control_titles_are_clean_and_within_the_limit() {
        let filters = vec![FilterNode::TextFilter {
            name: format!("Line\nbreak {}", "é".repeat(400)),
            initial: None,
        }];
        let form = FilterForm::build(&SourceId::parse("5").unwrap(), &filters);
        let title = &form.controls().next().unwrap().title;
        assert!(title.len() <= 256 && !title.contains('\n'), "{title:?}");
    }

    #[test]
    fn a_negative_source_id_keeps_the_id_inside_the_charset() {
        let source = SourceId::parse("-4242").unwrap();
        let form = FilterForm::build(&source, &mangadex_filters());
        for control in form.controls() {
            assert!(control.id.starts_with("f.-4242."));
            assert!(
                control
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
                "{}",
                control.id
            );
        }
    }
}
