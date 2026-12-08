//! The management pages: Libraries, Collections, Reading lists, Want to Read, Account and
//! Server.
//!
//! Every page is read when it opens or refreshes and never polled: the jobs the Libraries page
//! starts answer with a 200 that says they were queued, and Kavita offers no completion to wait
//! for. Collections, reading lists and Want to Read are read here; Ito's sync and its series
//! actions are what change them. The Account page shows the signed-in user, their roles, library
//! access and the name and dates of each auth key, and never a key's value.

use std::collections::BTreeMap;

use ito_rs::Error;
use ito_rs::actions::SystemIcon;
use ito_rs::pages::{
    Accessory, Badge, EmptyState, Layout, ManagementEntry, ManagementIndex, ManagementPage,
    Navigation, PageRequest, Progress, RefreshPolicy, Row, RowStatus, Section, Tone,
};
use ito_rs::sync::{EntryRef, MediaKindWire};
use ito_rs::wire::Envelope;

use crate::account::{self, Access};
use crate::actions;
use crate::api::{self, Client, Sharing};
use crate::dto::{
    AccountDto, AuthKeyDto, CollectionDto, JobDto, LibraryDto, Paged, ReadingListDto,
    ReadingListItemDto, SeriesDto, ServerInfoDto, ServerStatsDto,
};
use crate::error::{self, Failure, Result};
use crate::host::Host;
use crate::mapping;

/// The id of the Libraries page, in the management index and in action targets.
pub const LIBRARIES: &str = "libraries";
/// The id of the Collections page.
pub const COLLECTIONS: &str = "collections";
/// The id of one collection's members page; its `id` parameter is the collection.
pub const COLLECTION: &str = "collection";
/// The id of the Reading lists page.
pub const READING_LISTS: &str = "reading_lists";
/// The id of one reading list's items page; its `id` parameter is the reading list.
pub const READING_LIST: &str = "reading_list";
/// The id of the Want to Read page.
pub const WANT_TO_READ: &str = "want_to_read";
/// The id of the Account page.
pub const ACCOUNT: &str = "account";
/// The id of the Server page, in the management index and in action targets.
pub const SERVER: &str = "server";

/// The parameter that carries a collection's or reading list's id to its members page.
const ID_PARAM: &str = "id";

/// Rows a page may hold in one response; the host asks for at most this many.
const MAX_ROWS: u32 = 100;

/// The most pages a cursor may name, so a forged one can't ask Kavita for an absurd offset.
const MAX_PAGE: i32 = 100_000;

/// Auth keys listed on the Account page; a server with more says how many are left out.
const MAX_KEYS: usize = 100;

pub fn index() -> ManagementIndex {
    let entry = |id: &str, title: &str, subtitle: &str, icon| ManagementEntry {
        id: id.into(),
        title: title.into(),
        subtitle: Some(subtitle.into()),
        icon: Some(icon),
        badge: None,
    };
    ManagementIndex {
        v: 1,
        entries: vec![
            entry(
                LIBRARIES,
                "Libraries",
                "Scan and refresh your Kavita libraries.",
                SystemIcon::Folder,
            ),
            entry(
                COLLECTIONS,
                "Collections",
                "Series grouped in Kavita.",
                SystemIcon::Tray,
            ),
            entry(
                READING_LISTS,
                "Reading lists",
                "Ordered lists of chapters from the server.",
                SystemIcon::Bookmark,
            ),
            entry(
                WANT_TO_READ,
                "Want to Read",
                "The series on your Kavita Want to Read list.",
                SystemIcon::Plus,
            ),
            entry(
                ACCOUNT,
                "Account",
                "Your Kavita user, roles and auth keys.",
                SystemIcon::Info,
            ),
            entry(
                SERVER,
                "Server",
                "Kavita's version, statistics and scheduled jobs.",
                SystemIcon::Gear,
            ),
        ],
    }
}

///
/// # Errors
///
/// Fails for a page, parameter or cursor the plugin does not have, or when Kavita cannot be
/// read.
pub fn page(host: &impl Host, request: &PageRequest) -> Result<ManagementPage> {
    if request.v != 1 {
        return Err(invalid_page());
    }
    let limit = request.limit.clamp(1, MAX_ROWS);
    let page = match request.page_id.as_str() {
        LIBRARIES => libraries(host, request, limit)?,
        COLLECTIONS => collections(host, request, limit)?,
        COLLECTION => collection(host, request, limit)?,
        READING_LISTS => reading_lists(host, request, limit)?,
        READING_LIST => reading_list(host, request, limit)?,
        WANT_TO_READ => want_to_read(host, request, limit)?,
        ACCOUNT => account_page(host)?,
        SERVER => server(host)?,
        _ => return Err(invalid_page()),
    };
    // The same checks the host applies, so a page the SDK would refuse is an error here.
    page.validate().map_err(|_| error::unreadable_response())?;
    Ok(page)
}

fn invalid_page() -> Failure {
    error::refused(
        "request.invalid",
        "Ito asked Kavita for a page this plugin doesn't have.",
    )
}

fn invalid_cursor() -> Failure {
    error::refused(
        "cursor.invalid",
        "Ito asked Kavita for a page that doesn't exist.",
    )
}

/// Where a page of Kavita's own paging starts. The cursor carries the size so the pages keep
/// lining up even if the host later asks for a different number of rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Window {
    /// Counted from 1, as Kavita counts.
    page: i32,
    size: i32,
}

impl Window {
    fn parse(cursor: Option<&str>, limit: u32) -> Result<Self> {
        let (page, size) = match cursor {
            None => (1, limit),
            Some(cursor) => {
                let (page, size) = cursor.split_once(':').ok_or_else(invalid_cursor)?;
                (
                    page.parse().map_err(|_| invalid_cursor())?,
                    size.parse().map_err(|_| invalid_cursor())?,
                )
            }
        };
        if !(1..=MAX_PAGE).contains(&page) || !(1..=MAX_ROWS).contains(&size) {
            return Err(invalid_cursor());
        }
        let size = i32::try_from(size).map_err(|_| invalid_cursor())?;
        Ok(Self { page, size })
    }

    /// The cursor for the page after this one, if Kavita has more.
    fn next<T>(self, page: &Paged<T>) -> Result<Option<String>> {
        if !page.has_next() {
            return Ok(None);
        }
        if page.items.is_empty() || self.page >= MAX_PAGE {
            return Err(error::unreadable_response());
        }
        Ok(Some(format!("{}:{}", self.page + 1, self.size)))
    }
}

/// An offset cursor into a list Kavita sends whole.
fn offset(cursor: Option<&str>) -> Result<usize> {
    match cursor {
        None => Ok(0),
        Some(cursor) => cursor.parse().map_err(|_| invalid_cursor()),
    }
}

/// The rows `[offset, offset + limit)` of a whole list, and the cursor for what follows.
fn slice<'a, T>(
    items: &'a [T],
    cursor: Option<&str>,
    limit: u32,
) -> Result<(&'a [T], Option<String>)> {
    let limit = usize::try_from(limit).map_err(|_| invalid_cursor())?;
    let start = offset(cursor)?;
    if start > items.len() {
        return Err(invalid_cursor());
    }
    let end = (start + limit).min(items.len());
    Ok((
        &items[start..end],
        (end < items.len()).then(|| end.to_string()),
    ))
}

fn id_param(request: &PageRequest) -> Result<i64> {
    api::parse_id(request.params.get(ID_PARAM).ok_or_else(invalid_page)?)
}

fn row(id: &str, title: &str) -> Row {
    Row {
        id: id.into(),
        title: title.into(),
        subtitle: None,
        detail: None,
        image: None,
        badges: Vec::new(),
        progress: None,
        status: RowStatus::Normal,
        accessory: Accessory::None,
        navigation: None,
        primary_action: None,
        actions: Vec::new(),
    }
}

fn navigate(mut row: Row, navigation: Navigation) -> Row {
    row.navigation = Some(navigation);
    row.accessory = Accessory::Chevron;
    row
}

fn section(id: &str, title: Option<&str>, footer: Option<&str>, rows: Vec<Row>) -> Section {
    Section {
        id: id.into(),
        title: title.map(str::to_owned),
        footer: footer.map(str::to_owned),
        layout: Layout::List,
        rows,
        actions: Vec::new(),
    }
}

fn shell(title: &str, sections: Vec<Section>, refresh: RefreshPolicy) -> ManagementPage {
    ManagementPage {
        v: 1,
        title: title.into(),
        subtitle: None,
        sections,
        search: None,
        filters: Vec::new(),
        actions: Vec::new(),
        refresh,
        next_cursor: None,
        empty: None,
        footer: None,
    }
}

fn badge(text: &str, tone: Tone) -> Badge {
    Badge {
        text: text.into(),
        tone,
    }
}

/// How far `done` is through `total`, for a progress bar: `None` when there is nothing to show.
fn fraction(done: i64, total: i64) -> Option<f32> {
    if total <= 0 || done <= 0 {
        return None;
    }
    // A bar needs no more precision than `f32` has.
    Some((done.min(total) as f64 / total as f64) as f32)
}

/// `count` with its noun, in English: `1 chapter`, `3 chapters`.
fn counted(count: i64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The name a person gave a collection or reading list, or its id when it has none.
fn named(name: &str, id: i64) -> String {
    match name.trim() {
        "" => id.to_string(),
        name => name.to_owned(),
    }
}

/// The row that opens Kavita's web app in the browser.
fn web_row() -> Row {
    let mut row = navigate(
        row("web", "Open Kavita in your browser"),
        Navigation::ServerLink {
            relative_path: String::new(),
        },
    );
    row.subtitle = Some("Opens your server's home page.".into());
    row
}

fn empty(title: &str, message: &str, icon: SystemIcon) -> EmptyState {
    EmptyState {
        title: title.into(),
        message: Some(message.into()),
        icon: Some(icon),
    }
}

// ---- libraries --------------------------------------------------------------------------------

fn libraries(host: &impl Host, request: &PageRequest, limit: u32) -> Result<ManagementPage> {
    let client = Client::connect(host)?;
    let access = account::access(&client)?;
    let libraries = client.libraries()?;
    let (shown, next) = slice(&libraries, request.cursor.as_deref(), limit)?;
    let rows: Vec<Row> = shown
        .iter()
        .map(|library| library_row(library, access))
        .collect();
    let mut page = shell(
        "Libraries",
        vec![section(
            "libraries",
            None,
            Some(
                "Starting a job only asks Kavita to begin. It runs on the server, and Kavita doesn't report when it finishes. Library jobs need an administrator account.",
            ),
            rows,
        )],
        RefreshPolicy::Manual,
    );
    page.next_cursor = next;
    page.empty = libraries.is_empty().then(|| {
        empty(
            "No libraries",
            "This account can't see any Kavita libraries.",
            SystemIcon::Folder,
        )
    });
    Ok(page)
}

/// What kind of library this is, as Kavita names it.
fn library_kind(kind: i64) -> &'static str {
    match kind {
        0 => "Manga",
        1 | 5 => "Comics",
        2 => "Books",
        3 => "Images",
        4 => "Light novels",
        _ => "Library",
    }
}

fn library_row(library: &LibraryDto, access: Access) -> Row {
    let mut row = row(&library.id.to_string(), &named(&library.name, library.id));
    let scanned = crate::time::epoch_seconds_if_set(&library.last_scanned)
        .and_then(|_| library.last_scanned.get(..10));
    row.subtitle = Some(match scanned {
        Some(day) => format!("{} · scanned {day}", library_kind(library.kind)),
        None => format!("{} · not scanned yet", library_kind(library.kind)),
    });
    // A tap never starts a job; the actions sit in the row's menu.
    row.actions = actions::library_actions(access);
    row
}

// ---- collections ------------------------------------------------------------------------------

fn collections(host: &impl Host, request: &PageRequest, limit: u32) -> Result<ManagementPage> {
    let client = Client::connect(host)?;
    let me = client.account()?;
    let collections = client.visible_collections()?;
    let (shown, next) = slice(&collections, request.cursor.as_deref(), limit)?;
    let rows: Vec<Row> = shown
        .iter()
        .map(|collection| collection_row(collection, &me))
        .collect();
    let mut out = shell(
        "Collections",
        vec![section(
            "collections",
            None,
            Some(
                "These are your collections and the ones other users shared. Ito's category sync changes only your own; this page only lists them.",
            ),
            rows,
        )],
        RefreshPolicy::OnAppear,
    );
    out.next_cursor = next;
    out.empty = collections.is_empty().then(|| {
        empty(
            "No collections",
            "This account has no collections and none were shared with it.",
            SystemIcon::Tray,
        )
    });
    Ok(out)
}

fn collection_row(collection: &CollectionDto, me: &AccountDto) -> Row {
    let mut row = row(
        &collection.id.to_string(),
        &named(&collection.title, collection.id),
    );
    row.subtitle = Some(counted(collection.item_count, "series", "series"));
    if collection.promoted {
        row.badges.push(badge("Shared", Tone::Neutral));
    }
    if !collection.owner.is_empty() && !collection.owner.eq_ignore_ascii_case(&me.username) {
        row.detail = Some(format!("By {}", collection.owner));
    }
    navigate(
        row,
        Navigation::Page {
            page_id: COLLECTION.into(),
            params: BTreeMap::from([(ID_PARAM.into(), collection.id.to_string())]),
        },
    )
}

fn collection(host: &impl Host, request: &PageRequest, limit: u32) -> Result<ManagementPage> {
    let id = id_param(request)?;
    let window = Window::parse(request.cursor.as_deref(), limit)?;
    let client = Client::connect(host)?;
    let collection = client.collection(id)?;
    let page = client.collection_series_page(id, window.page, window.size)?;
    let next = window.next(&page)?;
    let rows: Vec<Row> = page.items.iter().map(series_row).collect();
    let mut out = shell(
        &named(&collection.title, collection.id),
        vec![section("series", None, None, rows)],
        RefreshPolicy::OnAppear,
    );
    out.next_cursor = next;
    out.empty = (page.items.is_empty() && window.page == 1).then(|| {
        empty(
            "No series",
            "This account can't see any series in this collection.",
            SystemIcon::Tray,
        )
    });
    Ok(out)
}

fn series_row(series: &SeriesDto) -> Row {
    let mut row = row(&series.id.to_string(), &mapping::series_title(series));
    row.subtitle = Some(series.library_name.clone()).filter(|name| !name.trim().is_empty());
    if let Some(value) = fraction(series.pages_read, series.pages) {
        row.progress = Some(Progress {
            value: Some(value),
            label: Some(format!(
                "{} of {} pages",
                series.pages_read.min(series.pages),
                series.pages
            )),
        });
    }
    navigate(
        row,
        Navigation::Entry {
            entry: EntryRef {
                kind: MediaKindWire::Manga,
                key: series.id.to_string(),
            },
        },
    )
}

// ---- reading lists ----------------------------------------------------------------------------

fn reading_lists(host: &impl Host, request: &PageRequest, limit: u32) -> Result<ManagementPage> {
    let window = Window::parse(request.cursor.as_deref(), limit)?;
    let client = Client::connect(host)?;
    let me = client.account()?;
    let page = client.reading_lists_page(window.page, window.size, Sharing::WithShared)?;
    let next = window.next(&page)?;
    let rows: Vec<Row> = page
        .items
        .iter()
        .map(|list| reading_list_row(list, &me))
        .collect();
    let mut out = shell(
        "Reading lists",
        vec![section(
            "reading_lists",
            None,
            Some("Ito only lists reading lists; create and edit them in Kavita."),
            rows,
        )],
        RefreshPolicy::OnAppear,
    );
    out.next_cursor = next;
    out.empty = (page.items.is_empty() && window.page == 1).then(|| {
        empty(
            "No reading lists",
            "This account has no reading lists and none were shared with it.",
            SystemIcon::Bookmark,
        )
    });
    Ok(out)
}

fn reading_list_row(list: &ReadingListDto, me: &AccountDto) -> Row {
    let mut row = row(&list.id.to_string(), &named(&list.title, list.id));
    row.subtitle = Some(counted(list.item_count, "chapter", "chapters"));
    if list.promoted {
        row.badges.push(badge("Shared", Tone::Neutral));
    }
    if !list.owner_user_name.is_empty() && !list.owner_user_name.eq_ignore_ascii_case(&me.username)
    {
        row.detail = Some(format!("By {}", list.owner_user_name));
    }
    navigate(
        row,
        Navigation::Page {
            page_id: READING_LIST.into(),
            params: BTreeMap::from([(ID_PARAM.into(), list.id.to_string())]),
        },
    )
}

fn reading_list(host: &impl Host, request: &PageRequest, limit: u32) -> Result<ManagementPage> {
    let id = id_param(request)?;
    let client = Client::connect(host)?;
    let list = client.reading_list(id)?;
    let items = client.reading_list_items(id)?;
    let (shown, next) = slice(&items, request.cursor.as_deref(), limit)?;
    let rows: Vec<Row> = shown.iter().map(item_row).collect();
    let mut out = shell(
        &named(&list.title, list.id),
        vec![section("items", None, None, rows)],
        RefreshPolicy::OnAppear,
    );
    out.next_cursor = next;
    out.empty = items.is_empty().then(|| {
        empty(
            "No chapters",
            "This reading list has no chapters.",
            SystemIcon::Bookmark,
        )
    });
    Ok(out)
}

fn item_row(item: &ReadingListItemDto) -> Row {
    let title = match item.title.trim() {
        "" => named(&item.series_name, item.series_id),
        title => title.to_owned(),
    };
    let mut row = row(&format!("item.{}", item.id), &title);
    row.subtitle = Some(item.series_name.clone()).filter(|name| !name.trim().is_empty());
    if let Some(value) = fraction(item.pages_read, item.pages_total) {
        row.progress = Some(Progress {
            value: Some(value),
            label: None,
        });
    }
    if item.series_id > 0 {
        row = navigate(
            row,
            Navigation::Entry {
                entry: EntryRef {
                    kind: MediaKindWire::Manga,
                    key: item.series_id.to_string(),
                },
            },
        );
    }
    row
}

// ---- want to read -----------------------------------------------------------------------------

fn want_to_read(host: &impl Host, request: &PageRequest, limit: u32) -> Result<ManagementPage> {
    let window = Window::parse(request.cursor.as_deref(), limit)?;
    let client = Client::connect(host)?;
    let page = client.want_to_read_page(window.page, window.size)?;
    let next = window.next(&page)?;
    let rows: Vec<Row> = page.items.iter().map(series_row).collect();
    let mut out = shell(
        "Want to Read",
        vec![section(
            "want_to_read",
            None,
            Some(
                "Your Kavita Want to Read list is Ito's library when library sync is on: titles you add to your library in Ito are added here, and titles you remove from it in Ito are removed from this list.",
            ),
            rows,
        )],
        RefreshPolicy::OnAppear,
    );
    out.next_cursor = next;
    out.empty = (page.items.is_empty() && window.page == 1).then(|| {
        empty(
            "Nothing on your list",
            "Series you add to Want to Read in Kavita show up here.",
            SystemIcon::Plus,
        )
    });
    Ok(out)
}

// ---- account ----------------------------------------------------------------------------------

fn account_page(host: &impl Host) -> Result<ManagementPage> {
    let client = Client::connect(host)?;
    let user = client.account()?;
    let libraries = client.libraries()?;

    let mut who = row("user", &named(&user.username, user.id));
    who.subtitle = Some("Signed-in account".into());
    let mut roles = row("roles", "Roles");
    roles.detail = Some(account::describe_roles(&user));
    let mut access = row("libraries", "Library access");
    access.detail = Some(counted(
        i64::try_from(libraries.len()).unwrap_or(i64::MAX),
        "library",
        "libraries",
    ));
    let mut rows = vec![who, roles, access];
    if let Some(restriction) = user
        .age_restriction
        .as_ref()
        .filter(|restriction| restriction.age_rating > 0)
    {
        let mut row = row("age_restriction", "Age restriction");
        row.detail = Some(if restriction.include_unknowns {
            "Restricted; unrated series are shown".into()
        } else {
            "Restricted; unrated series are hidden".into()
        });
        rows.push(row);
    }
    let mut sections = vec![section("account", Some("Account"), None, rows)];

    // The keys' names and dates only; a key's value is not even a field of what is read. Servers
    // that predate auth keys have no such endpoint and no such section; any other failure is
    // the page's, not an empty list.
    let keys = match client.auth_keys() {
        Ok(keys) => Some(keys),
        Err(Failure::Other(Error::NotFound(_))) => None,
        Err(failure) => return Err(failure),
    };
    if let Some(keys) = keys {
        let total = keys.len();
        let rows: Vec<Row> = keys.iter().take(MAX_KEYS).map(key_row).collect();
        let footer = if total == 0 {
            Some("This account has no auth keys.".to_owned())
        } else if total > MAX_KEYS {
            Some(format!(
                "Showing the first {MAX_KEYS} of {total} auth keys."
            ))
        } else {
            None
        };
        sections.push(section("keys", Some("Auth keys"), footer.as_deref(), rows));
    }
    sections.push(section("web", None, None, vec![web_row()]));

    let mut page = shell("Account", sections, RefreshPolicy::OnAppear);
    page.footer =
        Some("Ito never shows an auth key's value. Create and remove keys in Kavita.".into());
    Ok(page)
}

/// An auth key by its name and dates only; its value is never read.
fn key_row(key: &AuthKeyDto) -> Row {
    let mut row = row(
        &format!("key.{}", key.id),
        match key.name.trim() {
            "" => "Auth key",
            name => name,
        },
    );
    let created = crate::time::epoch_seconds_if_set(&key.created_at_utc)
        .and_then(|_| key.created_at_utc.get(..10))
        .map(|day| format!("Created {day}"));
    let expires = crate::time::epoch_seconds_if_set(&key.expires_at_utc)
        .and_then(|_| key.expires_at_utc.get(..10))
        .map(|day| format!("expires {day}"));
    row.subtitle = match (created, expires) {
        (Some(created), Some(expires)) => Some(format!("{created} · {expires}")),
        (Some(created), None) => Some(format!("{created} · never expires")),
        (None, Some(expires)) => Some(expires),
        (None, None) => None,
    };
    row
}

// ---- server -----------------------------------------------------------------------------------

fn server(host: &impl Host) -> Result<ManagementPage> {
    let client = Client::connect(host)?;
    let access = account::access(&client)?;
    let details = if access.administrator {
        server_details(&client)?
    } else {
        None
    };
    let Some((info, stats, jobs)) = details else {
        let mut page = shell(
            "Server",
            vec![section("web", None, None, vec![web_row()])],
            RefreshPolicy::OnAppear,
        );
        page.empty = Some(empty(
            "Administrator account needed",
            "Kavita only shows its version, statistics and scheduled jobs to administrators.",
            SystemIcon::Info,
        ));
        page.actions = actions::source_actions(Access {
            administrator: false,
            ..access
        });
        return Ok(page);
    };
    let mut page = shell(
        "Server",
        vec![
            section("server", None, None, info_rows(&info, &stats)),
            section(
                "jobs",
                Some("Scheduled jobs"),
                Some(
                    "Kavita runs these on its own schedule. Ito lists them and can start the server jobs above.",
                ),
                jobs.iter()
                    .enumerate()
                    .map(|(at, job)| job_row(at, job))
                    .collect(),
            ),
            section("web", None, None, vec![web_row()]),
        ],
        RefreshPolicy::OnAppear,
    );
    page.actions = actions::source_actions(access);
    page.footer = Some(
        "Server jobs affect everyone on the server. Kavita only reports that a job was queued, not when it finishes."
            .into(),
    );
    Ok(page)
}

/// What only an administrator may read. A server that says no to the role we thought we had
/// has the last word: the page then shows what a standard account sees.
fn server_details(
    client: &Client<'_, impl Host>,
) -> Result<Option<(ServerInfoDto, ServerStatsDto, Vec<JobDto>)>> {
    fn allowed<T>(read: Result<T>) -> Result<Option<T>> {
        match read {
            Ok(value) => Ok(Some(value)),
            Err(Failure::AdminRequired) => Ok(None),
            Err(failure) => Err(failure),
        }
    }
    let Some(info) = allowed(client.server_info())? else {
        return Ok(None);
    };
    let Some(stats) = allowed(client.server_stats())? else {
        return Ok(None);
    };
    let Some(jobs) = allowed(client.server_jobs())? else {
        return Ok(None);
    };
    Ok(Some((info, stats, jobs)))
}

fn info_rows(info: &ServerInfoDto, stats: &ServerStatsDto) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut add = |id: &str, title: &str, value: String| {
        if !value.trim().is_empty() {
            let mut row = row(id, title);
            row.detail = Some(value);
            rows.push(row);
        }
    };
    add("version", "Kavita version", info.kavita_version.clone());
    add(
        "host",
        "Runs in",
        if info.is_docker {
            "Docker"
        } else {
            "Not Docker"
        }
        .into(),
    );
    add("series", "Series", stats.series_count.to_string());
    add("volumes", "Volumes", stats.volume_count.to_string());
    add("chapters", "Chapters", stats.chapter_count.to_string());
    add("files", "Files", stats.total_files.to_string());
    add("size", "Library size", human_size(stats.total_size));
    rows
}

/// A byte count the way a person reads it: `24.8 KB`, `3.1 GB`.
fn human_size(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes.max(0) as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} B", bytes.max(0))
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn job_row(at: usize, job: &JobDto) -> Row {
    let mut row = row(
        &format!("job.{at}"),
        match job.title.trim() {
            "" => "Job",
            title => title,
        },
    );
    let last = crate::time::epoch_seconds_if_set(&job.last_execution_utc)
        .and_then(|_| job.last_execution_utc.get(..10))
        .map_or_else(|| "not run yet".to_owned(), |day| format!("last ran {day}"));
    row.subtitle = Some(last);
    row.detail = Some(job.cron.clone()).filter(|cron| !cron.is_empty());
    row
}
