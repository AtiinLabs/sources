//! The management pages: Libraries, Collections, Read lists, Account and Server.
//!
//! Every page is read when it opens or refreshes and never polled: the jobs the Libraries page
//! starts answer with a 202 that says they were queued, and Komga offers no completion to wait
//! for. Collections and read lists are read-only here; they are shared by every user, and Ito's
//! category sync is what changes collections. The Account page shows the signed-in user, their
//! roles and the comment and creation date of each API key, and never a key's value.

use std::collections::{BTreeMap, HashSet};

use ito_rs::actions::SystemIcon;
use ito_rs::pages::{
    Accessory, Badge, EmptyState, Layout, ManagementEntry, ManagementIndex, ManagementPage,
    Navigation, PageRequest, RefreshPolicy, Row, RowStatus, Section, Tone,
};
use ito_rs::sync::{EntryRef, MediaKindWire};
use ito_rs::wire::Envelope;

use crate::account::{self, Access};
use crate::actions;
use crate::api::{self, Client};
use crate::dto::{ApiKeyDto, BookDto, CollectionDto, LibraryDto, Paged, SeriesDto, ServerInfoDto};
use crate::error::{self, Failure, Result};
use crate::host::Host;
use crate::mapping;

/// The id of the Libraries page, in the management index and in action targets.
pub const LIBRARIES: &str = "libraries";
/// The id of the Collections page.
pub const COLLECTIONS: &str = "collections";
/// The id of one collection's members page; its `id` parameter is the collection.
pub const COLLECTION: &str = "collection";
/// The id of the Read lists page.
pub const READLISTS: &str = "readlists";
/// The id of one read list's books page; its `id` parameter is the read list.
pub const READLIST: &str = "readlist";
/// The id of the Account page.
pub const ACCOUNT: &str = "account";
/// The id of the Server page, in the management index and in action targets.
pub const SERVER: &str = "server";

/// The parameter that carries a collection's or read list's id to its members page.
const ID_PARAM: &str = "id";

/// Rows a page may hold in one response; the host asks for at most this many.
const MAX_ROWS: usize = 100;

/// The most pages a cursor may name, so a forged one can't ask Komga for an absurd offset.
const MAX_PAGE: i32 = 100_000;

/// API keys listed on the Account page; a server with more says how many are left out.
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
                "Scan, analyze and refresh your Komga libraries.",
                SystemIcon::Folder,
            ),
            entry(
                COLLECTIONS,
                "Collections",
                "Series grouped on the server.",
                SystemIcon::Tray,
            ),
            entry(
                READLISTS,
                "Read lists",
                "Ordered lists of books from the server.",
                SystemIcon::Bookmark,
            ),
            entry(
                ACCOUNT,
                "Account",
                "Your Komga user, roles and API keys.",
                SystemIcon::Info,
            ),
            entry(
                SERVER,
                "Server",
                "Komga's version and task queue.",
                SystemIcon::Gear,
            ),
        ],
    }
}

pub fn page(host: &impl Host, request: &PageRequest) -> Result<ManagementPage> {
    if request.v != 1 {
        return Err(invalid_page());
    }
    let limit = (request.limit as usize).clamp(1, MAX_ROWS);
    let page = match request.page_id.as_str() {
        LIBRARIES => libraries(host, request, limit)?,
        COLLECTIONS => collections(host, request, limit)?,
        COLLECTION => collection(host, request, limit)?,
        READLISTS => readlists(host, request, limit)?,
        READLIST => readlist(host, request, limit)?,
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
        "Ito asked Komga for a page this plugin doesn't have.",
    )
}

fn invalid_cursor() -> Failure {
    error::refused(
        "cursor.invalid",
        "Ito asked Komga for a page that doesn't exist.",
    )
}

/// Where a page of Komga's own paging starts. The cursor carries the size so the pages keep
/// lining up even if the host later asks for a different number of rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Window {
    /// Counted from 0, as Komga counts.
    page: i32,
    size: i32,
}

impl Window {
    fn parse(cursor: Option<&str>, limit: usize) -> Result<Self> {
        let Some(cursor) = cursor else {
            return Ok(Self {
                page: 0,
                // `limit` is clamped to `MAX_ROWS`, so it always fits.
                size: limit as i32,
            });
        };
        let (page, size) = cursor.split_once(':').ok_or_else(invalid_cursor)?;
        let page: i32 = page.parse().map_err(|_| invalid_cursor())?;
        let size: i32 = size.parse().map_err(|_| invalid_cursor())?;
        if !(0..=MAX_PAGE).contains(&page) || !(1..=MAX_ROWS as i32).contains(&size) {
            return Err(invalid_cursor());
        }
        Ok(Self { page, size })
    }

    /// The cursor for the page after this one, if Komga has more. A page that promises more and
    /// is empty would repeat forever.
    fn next<T>(self, page: &Paged<T>) -> Result<Option<String>> {
        if !page.has_next() {
            return Ok(None);
        }
        if page.content.is_empty() || self.page >= MAX_PAGE {
            return Err(error::unreadable_response());
        }
        Ok(Some(format!("{}:{}", self.page + 1, self.size)))
    }
}

fn id_param(request: &PageRequest) -> Result<&str> {
    let id = request.params.get(ID_PARAM).ok_or_else(invalid_page)?;
    api::validate_book_key(id)?;
    Ok(id)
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

/// `count` with its noun, in English: `1 book`, `3 books`.
fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The name a person gave a collection or read list, or its id when it has none.
fn named<'a>(name: &'a str, id: &'a str) -> &'a str {
    match name.trim() {
        "" => id,
        name => name,
    }
}

/// The row that opens Komga's web app in the browser.
fn web_row() -> Row {
    let mut row = navigate(
        row("web", "Open Komga in your browser"),
        Navigation::ServerLink {
            relative_path: String::new(),
        },
    );
    row.subtitle = Some("Opens your server's home page.".into());
    row
}

// ---- libraries --------------------------------------------------------------------------------

fn libraries(host: &impl Host, request: &PageRequest, limit: usize) -> Result<ManagementPage> {
    let offset: usize = match request.cursor.as_deref() {
        None => 0,
        Some(cursor) => cursor.parse().map_err(|_| invalid_cursor())?,
    };
    let client = Client::connect(host)?;
    let access = account::access(&client)?;
    let libraries = client.libraries()?;
    if offset > libraries.len() {
        return Err(invalid_cursor());
    }
    let end = (offset + limit).min(libraries.len());
    let rows: Vec<Row> = libraries[offset..end]
        .iter()
        .map(|library| library_row(library, access))
        .collect();
    let mut page = shell(
        "Libraries",
        vec![section(
            "libraries",
            None,
            Some(
                "Starting a job only asks Komga to begin. It runs on the server, and Komga doesn't report when it finishes. Library jobs need an administrator account.",
            ),
            rows,
        )],
        RefreshPolicy::Manual,
    );
    page.next_cursor = (end < libraries.len()).then(|| end.to_string());
    page.empty = libraries.is_empty().then(|| EmptyState {
        title: "No libraries".into(),
        message: Some("This account can't see any Komga libraries.".into()),
        icon: Some(SystemIcon::Folder),
    });
    Ok(page)
}

fn library_row(library: &LibraryDto, access: Access) -> Row {
    let mut row = row(&library.id, named(&library.name, &library.id));
    row.subtitle = Some(library.root.clone()).filter(|root| !root.is_empty());
    if library.unavailable {
        row.badges = vec![badge("Unavailable", Tone::Warning)];
        row.status = RowStatus::Warning;
    }
    // A tap never starts a job; the actions sit in the row's menu.
    row.actions = actions::library_actions(access);
    row
}

// ---- collections ------------------------------------------------------------------------------

fn collections(host: &impl Host, request: &PageRequest, limit: usize) -> Result<ManagementPage> {
    let window = Window::parse(request.cursor.as_deref(), limit)?;
    let client = Client::connect(host)?;
    let page = client.collections_page(window.page, window.size)?;
    let next = window.next(&page)?;
    let rows: Vec<Row> = page.content.iter().map(collection_row).collect();
    let mut out = shell(
        "Collections",
        vec![section(
            "collections",
            None,
            Some(
                "Collections are shared by everyone on the server. This page only lists them; changing one needs an administrator account.",
            ),
            rows,
        )],
        RefreshPolicy::OnAppear,
    );
    out.next_cursor = next;
    out.empty = (page.content.is_empty() && window.page == 0).then(|| EmptyState {
        title: "No collections".into(),
        message: Some("This server has no collections this account can see.".into()),
        icon: Some(SystemIcon::Tray),
    });
    Ok(out)
}

fn collection_row(collection: &CollectionDto) -> Row {
    let mut row = row(&collection.id, named(&collection.name, &collection.id));
    let members = collection.series_ids.len();
    row.subtitle = Some(if collection.filtered {
        counted(members, "visible series", "visible series")
    } else {
        counted(members, "series", "series")
    });
    if collection.ordered {
        row.badges.push(badge("Ordered", Tone::Neutral));
    }
    if collection.filtered {
        row.badges.push(badge("Partly hidden", Tone::Warning));
        row.detail = Some("Some series are hidden from this account.".into());
    }
    navigate(
        row,
        Navigation::Page {
            page_id: COLLECTION.into(),
            params: BTreeMap::from([(ID_PARAM.into(), collection.id.clone())]),
        },
    )
}

fn collection(host: &impl Host, request: &PageRequest, limit: usize) -> Result<ManagementPage> {
    let id = id_param(request)?;
    let window = Window::parse(request.cursor.as_deref(), limit)?;
    let client = Client::connect(host)?;
    let collection = client.collection(id)?;
    let page = client.collection_series_page(id, window.page, window.size)?;
    let next = window.next(&page)?;
    let rows: Vec<Row> = page.content.iter().map(series_row).collect();
    let mut out = shell(
        named(&collection.name, &collection.id),
        vec![section(
            "series",
            None,
            collection
                .filtered
                .then_some("Komga hides some of this collection's series from this account."),
            rows,
        )],
        RefreshPolicy::OnAppear,
    );
    out.next_cursor = next;
    out.empty = (page.content.is_empty() && window.page == 0).then(|| EmptyState {
        title: "No series".into(),
        message: Some("This account can't see any series in this collection.".into()),
        icon: Some(SystemIcon::Tray),
    });
    Ok(out)
}

fn series_row(series: &SeriesDto) -> Row {
    let mut row = row(&series.id, mapping::series_title(series));
    row.subtitle = Some(counted(series.books_count.max(0) as usize, "book", "books"));
    if series.deleted {
        // A series in Komga's trash can't be opened in Ito.
        row.badges.push(badge("In Komga's trash", Tone::Warning));
        row.status = RowStatus::Warning;
        return row;
    }
    navigate(
        row,
        Navigation::Entry {
            entry: EntryRef {
                kind: MediaKindWire::Manga,
                key: series.id.clone(),
            },
        },
    )
}

// ---- read lists -------------------------------------------------------------------------------

fn readlists(host: &impl Host, request: &PageRequest, limit: usize) -> Result<ManagementPage> {
    let window = Window::parse(request.cursor.as_deref(), limit)?;
    let client = Client::connect(host)?;
    let page = client.readlists_page(window.page, window.size)?;
    let next = window.next(&page)?;
    let rows: Vec<Row> = page
        .content
        .iter()
        .map(|readlist| {
            let mut row = row(&readlist.id, named(&readlist.name, &readlist.id));
            let members = readlist.book_ids.len();
            row.subtitle = Some(if readlist.filtered {
                counted(members, "visible book", "visible books")
            } else {
                counted(members, "book", "books")
            });
            if readlist.filtered {
                row.badges.push(badge("Partly hidden", Tone::Warning));
                row.detail = Some("Some books are hidden from this account.".into());
            }
            navigate(
                row,
                Navigation::Page {
                    page_id: READLIST.into(),
                    params: BTreeMap::from([(ID_PARAM.into(), readlist.id.clone())]),
                },
            )
        })
        .collect();
    let mut out = shell(
        "Read lists",
        vec![section(
            "readlists",
            None,
            Some("Read lists are shared by everyone on the server. Ito only lists them."),
            rows,
        )],
        RefreshPolicy::OnAppear,
    );
    out.next_cursor = next;
    out.empty = (page.content.is_empty() && window.page == 0).then(|| EmptyState {
        title: "No read lists".into(),
        message: Some("This server has no read lists this account can see.".into()),
        icon: Some(SystemIcon::Bookmark),
    });
    Ok(out)
}

fn readlist(host: &impl Host, request: &PageRequest, limit: usize) -> Result<ManagementPage> {
    let id = id_param(request)?;
    let window = Window::parse(request.cursor.as_deref(), limit)?;
    let client = Client::connect(host)?;
    let readlist = client.readlist(id)?;
    let page = client.readlist_books_page(id, window.page, window.size)?;
    let next = window.next(&page)?;
    let mut seen = HashSet::new();
    let rows: Vec<Row> = page
        .content
        .iter()
        .map(|book| book_row(book, &mut seen))
        .collect();
    let mut out = shell(
        named(&readlist.name, &readlist.id),
        vec![section(
            "books",
            None,
            readlist
                .filtered
                .then_some("Komga hides some of this read list's books from this account."),
            rows,
        )],
        RefreshPolicy::OnAppear,
    );
    out.next_cursor = next;
    out.empty = (page.content.is_empty() && window.page == 0).then(|| EmptyState {
        title: "No books".into(),
        message: Some("This account can't see any book in this read list.".into()),
        icon: Some(SystemIcon::Bookmark),
    });
    Ok(out)
}

fn book_row(book: &BookDto, seen: &mut HashSet<String>) -> Row {
    // A page may not repeat a row id, and nothing says a list can't hold a book twice.
    let mut id = book.id.clone();
    let mut copy = 2;
    while !seen.insert(id.clone()) {
        id = format!("{}.{copy}", book.id);
        copy += 1;
    }
    let title = match book.metadata.title.trim() {
        "" => named(&book.name, &book.id),
        title => title,
    };
    let mut row = row(&id, title);
    row.subtitle = Some(book.series_title.clone()).filter(|title| !title.trim().is_empty());
    if book.deleted {
        row.badges.push(badge("In Komga's trash", Tone::Warning));
        row.status = RowStatus::Warning;
    }
    row
}

// ---- account ----------------------------------------------------------------------------------

fn account_page(host: &impl Host) -> Result<ManagementPage> {
    let client = Client::connect(host)?;
    let Some(user) = client.account()? else {
        let mut page = shell(
            "Account",
            vec![section("web", None, None, vec![web_row()])],
            RefreshPolicy::OnAppear,
        );
        page.empty = Some(EmptyState {
            title: "Account details unavailable".into(),
            message: Some(
                "This Komga server doesn't offer account details to Ito. Update Komga to see them here."
                    .into(),
            ),
            icon: Some(SystemIcon::Info),
        });
        return Ok(page);
    };

    let mut who = row("user", named(&user.email, "Signed in"));
    who.subtitle = Some("Signed-in account".into());
    let mut roles = row("roles", "Roles");
    roles.detail = Some(account::describe_roles(&user));
    let mut access = row("libraries", "Library access");
    access.detail = Some(if user.shared_all_libraries {
        "All libraries".into()
    } else {
        counted(user.shared_libraries_ids.len(), "library", "libraries")
    });
    let mut sections = vec![section(
        "account",
        Some("Account"),
        None,
        vec![who, roles, access],
    )];

    if let Some(keys) = client.api_keys()? {
        let total = keys.len();
        let rows: Vec<Row> = keys.iter().take(MAX_KEYS).map(key_row).collect();
        let footer = if total == 0 {
            Some("This account has no API keys.".to_owned())
        } else if total > MAX_KEYS {
            Some(format!("Showing the first {MAX_KEYS} of {total} API keys."))
        } else {
            None
        };
        sections.push(section("keys", Some("API keys"), footer.as_deref(), rows));
    }
    sections.push(section("web", None, None, vec![web_row()]));

    let mut page = shell("Account", sections, RefreshPolicy::OnAppear);
    page.footer =
        Some("Ito never shows an API key's value. Create and remove keys in Komga.".into());
    Ok(page)
}

/// An API key by its comment and creation date only; its value is never read.
fn key_row(key: &ApiKeyDto) -> Row {
    let mut row = row(
        &format!("key.{}", key.id),
        match key.comment.trim() {
            "" => "API key",
            comment => comment,
        },
    );
    // `YYYY-MM-DDTHH:MM:SSZ`; the date alone is what a person needs.
    row.subtitle = key
        .created_date
        .get(..10)
        .filter(|date| date.as_bytes().get(4) == Some(&b'-'))
        .map(|date| format!("Created {date}"));
    row
}

// ---- server -----------------------------------------------------------------------------------

fn server(host: &impl Host) -> Result<ManagementPage> {
    let client = Client::connect(host)?;
    let mut access = account::access(&client)?;
    let info = if access == Access::Standard {
        None
    } else {
        match client.server_info() {
            Ok(info) => Some(info),
            // A server that can't tell the role still says no here.
            Err(Failure::Rejected(message)) if message == error::ADMIN_REQUIRED => None,
            Err(failure) => return Err(failure),
        }
    };
    let Some(info) = info else {
        access = Access::Standard;
        let mut page = shell(
            "Server",
            vec![section("web", None, None, vec![web_row()])],
            RefreshPolicy::OnAppear,
        );
        page.empty = Some(EmptyState {
            title: "Administrator account needed".into(),
            message: Some("Komga only shows its version and task queue to administrators.".into()),
            icon: Some(SystemIcon::Info),
        });
        page.actions = actions::source_actions(access);
        return Ok(page);
    };
    let mut page = shell(
        "Server",
        vec![
            section("server", None, None, info_rows(&info)),
            section("web", None, None, vec![web_row()]),
        ],
        RefreshPolicy::OnAppear,
    );
    page.actions = actions::source_actions(access);
    page.footer = Some(
        "Clearing the task queue affects everyone on the server: it drops the scans, analyses and refreshes still waiting."
            .into(),
    );
    Ok(page)
}

fn info_rows(info: &ServerInfoDto) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut add = |id: &str, title: &str, value: String| {
        if !value.trim().is_empty() {
            let mut row = row(id, title);
            row.detail = Some(value);
            rows.push(row);
        }
    };
    add("version", "Komga version", info.build.version.clone());
    add("commit", "Build", info.git.commit.id.clone());
    add("java", "Java", info.java.version.clone());
    add(
        "os",
        "Operating system",
        [info.os.name.as_str(), info.os.arch.as_str()]
            .iter()
            .filter(|part| !part.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" "),
    );
    rows
}
