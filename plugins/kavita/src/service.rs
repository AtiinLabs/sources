//! What the plugin does, one function per `MangaProvider` method, written against [`Host`].
//!
//! [`crate::Kavita`] calls these with the real host; the tests call them with a fake one.

use ito_rs::Result;
use ito_rs::models::manga::{Chapter, Manga, PageResult};
use ito_rs::models::{
    ContentKind, HomeComponent, HomeComponentValue, HomeLayout, Listing, Page, PageContent,
    PluginImageRequest,
};

use crate::account::Access;
use crate::api::{self, Client, PAGE_SIZE, SeriesQuery};
use crate::book;
use crate::dto::{Paged, SeriesDto};
use crate::error::{self, Failure};
use crate::host::Host;
use crate::image::Image;
use crate::mapping;
use crate::session;
use crate::settings::Settings;

/// The id of the listing that spans every library.
pub const ALL_LISTING: &str = "all";

/// The id of the listing of the user's Want to Read list.
pub const WANT_TO_READ_LISTING: &str = "want_to_read";

/// The most pages one chapter may have; a server claiming more is not telling the truth.
const MAX_CHAPTER_PAGES: i64 = 20_000;

/// The home screen: what the user is reading, what is new, and the way into the libraries.
///
/// Sections are scrollers of series: "On deck" (the series the user is partway through, with
/// its next chapter to read), "Recently added", "Recently updated", "Want to read", then
/// "All series" and, when the server has several libraries, one section per library; those
/// headers link to the full listing, which is how Ito offers a listing. A section with
/// nothing in it is left out.
///
/// Ito shows an empty home when a plugin fails, with no message. So a problem the user can
/// fix (no server URL, no credentials, a rejected sign-in, an unreachable server) is not an
/// error here: the home is a single empty section whose title and subtitle say what to do.
/// Those are the problems every section would meet, so the first one ends the home. Anything
/// else (a server error, a response that isn't Kavita's) is that section's own: it appears
/// empty with the reason under its title, and the others still load. Errors from the other
/// methods stay errors.
pub fn home(host: &impl Host) -> Result<HomeLayout> {
    let client = match Client::connect(host) {
        Ok(client) => client,
        Err(Failure::NotConfigured) => return Ok(notice(NOT_CONFIGURED_NOTICE)),
        Err(Failure::MissingCredentials) => return Ok(notice(MISSING_CREDENTIALS_NOTICE)),
        Err(Failure::Rejected(_)) => return Ok(notice(REJECTED_NOTICE)),
        Err(Failure::Unreachable) => {
            return Ok(unreachable_notice(
                Settings::load(host)
                    .ok()
                    .as_ref()
                    .map(|s| s.server_url.as_str()),
            ));
        }
        Err(other) => return Err(other.into()),
    };
    match feeds(&client) {
        Ok(layout) => Ok(layout),
        Err(Failure::Rejected(_) | Failure::AdminRequired) => Ok(notice(REJECTED_NOTICE)),
        Err(Failure::Unreachable) => Ok(unreachable_notice(Some(client.base()))),
        Err(other) => Err(other.into()),
    }
}

/// What stops the home at once: a failure every section would meet again, which would only
/// make the user wait through each of them.
fn ends_home(failure: &Failure) -> bool {
    matches!(
        failure,
        Failure::Unreachable | Failure::Rejected(_) | Failure::AdminRequired
    )
}

fn feeds(client: &Client<'_, impl Host>) -> error::Result<HomeLayout> {
    let base = client.base();
    let mut components = Vec::new();
    let mut add = |title: &str,
                   listing: Option<Listing>,
                   cards: error::Result<Vec<Manga>>|
     -> error::Result<()> {
        match cards {
            Ok(cards) => components.extend(section(title, cards, listing)),
            Err(failure) if ends_home(&failure) => return Err(failure),
            Err(failure) => components.push(failed_section(title, &failure)),
        }
        Ok(())
    };
    let listing = |id: &str, name: &str| Listing {
        id: id.to_owned(),
        name: name.to_owned(),
        kind: 0,
    };

    add(
        "On deck",
        None,
        client
            .on_deck(PAGE_SIZE)
            .map(|page| series_cards(&page.items, base)),
    )?;
    add(
        "Recently added",
        None,
        client
            .recently_added(PAGE_SIZE)
            .map(|page| series_cards(&page.items, base)),
    )?;
    add(
        "Recently updated",
        None,
        client.recently_updated().map(|updated| {
            mapping::dedupe(
                updated
                    .iter()
                    .take(usize::try_from(PAGE_SIZE).unwrap_or_default())
                    .map(|item| mapping::series_stub(item.series_id, &item.series_name))
                    .collect(),
            )
        }),
    )?;
    add(
        "Want to read",
        Some(listing(WANT_TO_READ_LISTING, "Want to read")),
        client
            .want_to_read_page(1, PAGE_SIZE)
            .map(|page| series_cards(&page.items, base)),
    )?;
    add(
        "All series",
        Some(listing(ALL_LISTING, "All series")),
        client
            .series_page(SeriesQuery::All, 1, PAGE_SIZE)
            .map(|page| series_cards(&page.items, base)),
    )?;

    // With a single library "All series" already is that library.
    match client.libraries() {
        Ok(libraries) if libraries.len() > 1 => {
            for library in libraries {
                add(
                    &library.name,
                    Some(listing(&library.id.to_string(), &library.name)),
                    client
                        .series_page(SeriesQuery::Library(library.id), 1, PAGE_SIZE)
                        .map(|page| series_cards(&page.items, base)),
                )?;
            }
        }
        Ok(_) => {}
        Err(failure) => add("Libraries", None, Err(failure))?,
    }

    Ok(HomeLayout { components })
}

/// A section that could not be read: empty, with the reason under its title.
fn failed_section(title: &str, failure: &Failure) -> HomeComponent {
    HomeComponent {
        title: Some(title.to_owned()),
        subtitle: Some(failure.to_string()),
        value: HomeComponentValue::Scroller(Vec::new(), None),
    }
}

/// What the home screen says when it has nothing to show: a title and what to do about it.
struct Notice {
    title: &'static str,
    subtitle: &'static str,
}

const NOT_CONFIGURED_NOTICE: Notice = Notice {
    title: "Connect your Kavita server",
    subtitle: "Tap the gear icon above and add your server URL and an API key (or username and password).",
};
const MISSING_CREDENTIALS_NOTICE: Notice = Notice {
    title: "Add your Kavita sign-in",
    subtitle: "Tap the gear icon above and add an API key, or your username and password.",
};
const REJECTED_NOTICE: Notice = Notice {
    title: "Kavita rejected the sign-in",
    subtitle: "Check the API key or password in the plugin settings.",
};
const UNREACHABLE_TITLE: &str = "Can't reach your Kavita server";

/// A home that is one empty section carrying the message.
fn notice(notice: Notice) -> HomeLayout {
    message_home(notice.title, notice.subtitle.to_owned())
}

/// The server did not answer, or answered with something that isn't Kavita. The subtitle names
/// the host only: no scheme, credentials, path or query.
fn unreachable_notice(server_url: Option<&str>) -> HomeLayout {
    let subtitle = match server_url.and_then(host_name) {
        Some(name) => format!("Check that {name} is running and reachable from this device."),
        None => {
            "Check that your Kavita server is running and reachable from this device.".to_owned()
        }
    };
    message_home(UNREACHABLE_TITLE, subtitle)
}

fn message_home(title: &str, subtitle: String) -> HomeLayout {
    HomeLayout {
        components: vec![HomeComponent {
            title: Some(title.to_owned()),
            subtitle: Some(subtitle),
            value: HomeComponentValue::Scroller(Vec::new(), None),
        }],
    }
}

/// The `host[:port]` of a server URL, dropping the scheme, any `user:password@`, the path,
/// the query and the fragment. `None` if nothing is left.
fn host_name(server_url: &str) -> Option<&str> {
    let rest = server_url
        .split_once("://")
        .map_or(server_url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let name = authority.rsplit('@').next().unwrap_or_default().trim();
    (!name.is_empty()).then_some(name)
}

/// One page of a listing: every library, one library, or Want to Read.
///
/// # Errors
///
/// Fails when the server is not configured or cannot be read, or when the listing id is not
/// a library.
pub fn manga_list(host: &impl Host, listing: &Listing, page: i32) -> Result<PageResult> {
    let client = Client::connect(host)?;
    let series = match listing.id.as_str() {
        WANT_TO_READ_LISTING => client.want_to_read_page(page, PAGE_SIZE)?,
        ALL_LISTING => client.series_page(SeriesQuery::All, page, PAGE_SIZE)?,
        library => client.series_page(
            SeriesQuery::Library(api::parse_id(library)?),
            page,
            PAGE_SIZE,
        )?,
    };
    Ok(page_result(series, client.base()))
}

/// One page of search results. An empty query lists everything.
///
/// # Errors
///
/// Fails when the server is not configured, refuses the sign-in or cannot be reached.
pub fn search(host: &impl Host, query: &str, page: i32) -> Result<PageResult> {
    let client = Client::connect(host)?;
    let query = query.trim();
    let query = if query.is_empty() {
        SeriesQuery::All
    } else {
        SeriesQuery::Search(query)
    };
    let series = client.series_page(query, page, PAGE_SIZE)?;
    Ok(page_result(series, client.base()))
}

/// Refreshes a title: its details, its chapters, both or neither, as Ito asks. What isn't
/// refreshed stays as Ito sent it.
///
/// # Errors
///
/// Fails when the title key is not a series id, or when Kavita cannot be read.
pub fn manga_update(
    host: &impl Host,
    mut manga: Manga,
    needs_details: bool,
    needs_chapters: bool,
) -> Result<Manga> {
    if !needs_details && !needs_chapters {
        return Ok(manga);
    }
    let id = api::parse_id(&manga.key)?;
    let client = Client::connect(host)?;
    if needs_details {
        let series = client.series(id)?;
        let metadata = client.series_metadata(id)?;
        let fresh = mapping::series_to_manga(&series, Some(&metadata), client.base());
        manga = Manga {
            chapters: manga.chapters,
            ..fresh
        };
    }
    if needs_chapters {
        manga.chapters = Some(mapping::chapters(&client.series_detail(id)?));
    }
    Ok(manga)
}

/// Chapter content uses plugin-owned locators; credentials are resolved only when loaded.
///
/// # Errors
///
/// Fails when Kavita reports no pages for the chapter, or an EPUB with nothing readable.
pub fn page_list(host: &impl Host, chapter: &Chapter) -> Result<Vec<Page>> {
    let id = api::parse_id(&chapter.key)?;
    let client = Client::connect(host)?;
    let info = client.chapter_info(id)?;
    if info.pages <= 0 || info.pages > MAX_CHAPTER_PAGES {
        return Err(ito_rs::Error::Host(
            "Kavita reports no readable pages for this chapter.".into(),
        ));
    }
    if chapter.kind == ContentKind::Text {
        let mut content: Vec<book::Block> = Vec::new();
        for spine in 0..info.pages {
            let html = client.book_page(id, spine)?;
            content.extend(book::convert(host, &html, id)?);
        }
        if content.is_empty() {
            return Err(ito_rs::Error::Host(
                "Kavita's EPUB contains no readable content.".into(),
            ));
        }
        return content
            .into_iter()
            .enumerate()
            .map(|(index, content)| {
                let index = i32::try_from(index).map_err(|_| {
                    ito_rs::Error::Host("Kavita's EPUB has too much content.".into())
                })?;
                Ok(mapping::page(index, content.into_content()))
            })
            .collect();
    }
    (0..info.pages)
        .map(|index| {
            let index_i32 = i32::try_from(index)
                .map_err(|_| ito_rs::Error::Host("Kavita reports too many pages.".into()))?;
            Ok(mapping::page(
                index_i32,
                PageContent::Url(mapping::page_url(id, index)),
            ))
        })
        .collect()
}

/// Completes a chapter; the host owns durable delivery and target-scope authorization. The
/// chapter must belong to the title Ito says it does, which the series' own detail shows:
/// Kavita's `chapter-info` would extract the chapter's archive to answer.
///
/// Delivery is at least once, so a chapter that is already complete is not written again: Kavita
/// would stamp it read once more and report it to the user's trackers once more.
///
/// # Errors
///
/// Fails when the chapter is not part of the title, or when Kavita does not acknowledge it.
pub fn mark_chapter_read(host: &impl Host, media_key: &str, chapter_key: &str) -> Result<()> {
    let series = api::parse_id(media_key)?;
    let chapter = api::parse_id(chapter_key)?;
    let client = Client::connect(host)?;
    let detail = client.series_detail(series)?;
    let Some((current, _)) = mapping::flatten(&detail)
        .into_iter()
        .find(|(candidate, _)| candidate.id == chapter)
    else {
        return Err(error::refused(
            "chapter.not_in_entry",
            "That chapter isn't part of this title on Kavita.",
        )
        .into());
    };
    if mapping::is_complete(current) {
        return Ok(());
    }
    Ok(client.mark_chapter_read(series, chapter)?)
}

/// The id of the settings screen's connection check.
pub const TEST_CONNECTION: &str = "test_connection";

/// Runs a settings action by id. An id the plugin never declared is not handled, so the host
/// cannot mistake it for a successful check, and nothing is requested.
pub fn run_settings_action(host: &impl Host, action_id: &str) -> Result<String> {
    match action_id {
        TEST_CONNECTION => test_connection(host),
        _ => Err(ito_rs::Error::Unsupported),
    }
}

/// The settings screen's "Test connection": reads with the settings the host supplies, which
/// may include an unsaved key. It names the account and whether it is an administrator, which
/// is what decides if Kavita's server jobs and statistics will be allowed. It changes no
/// library or reading data. A username and password are signed in for real, with the
/// password given and not a key remembered from before (that would let a wrong password
/// pass), and the account key Kavita answers with is remembered for later requests, as any
/// sign-in does. Failures keep their categories and sentences.
///
/// # Errors
///
/// Fails with the same sentences the other operations use for a missing setting, a rejected
/// sign-in or an unreachable server.
pub fn test_connection(host: &impl Host) -> Result<String> {
    session::forget_stale_key(host);
    let client = Client::connect(host)?;
    let user = client.account()?;
    let libraries = match client.libraries()?.len() {
        0 => "No libraries are shared with this account.".to_owned(),
        1 => "1 library is available.".to_owned(),
        count => format!("{count} libraries are available."),
    };
    let access = Access::of(&user);
    let role = if access.administrator {
        "This account is an administrator."
    } else if access.read_only {
        "This account is not an administrator and is read-only, so server jobs and collection changes are unavailable."
    } else {
        "This account is not an administrator, so server jobs are unavailable."
    };
    let version = match user.kavita_version.trim() {
        "" => String::new(),
        version => format!(" {version}"),
    };
    let who = match user.username.trim() {
        "" => String::new(),
        name => format!(" as {name}"),
    };
    let mut message = format!("Connected to Kavita{version}{who}. {role} {libraries}");
    if client.auth_kind() == crate::settings::AuthKind::ApiKey
        && let Ok(Some(expiry)) = client.auth_key_expiry()
        && let Some(day) = expiry.get(..10)
    {
        message.push_str(&format!(" The API key expires on {day}."));
    }
    Ok(message)
}

/// The configured server is the sole image authority; never derive it from an image path.
///
/// This is a base URL, possibly including a reverse-proxy path prefix. Ito normalizes it to
/// its scheme/host/effective-port origin for the native destination and redirect checks.
/// Loading settings also preserves the typed setup error when configuration is missing.
pub fn image_origins(host: &impl Host) -> Result<Vec<String>> {
    Ok(vec![Settings::load(host)?.server_url])
}

/// Resolve a plugin image path without sending a request. Validate before building the
/// destination or attaching the key, using the same policy as the legacy byte path.
///
/// # Errors
///
/// Fails when the path is not one of the image endpoints the plugin builds, or when the
/// server is not configured.
pub fn image_request(host: &impl Host, path: &str) -> Result<PluginImageRequest> {
    let image = Image::parse(path)?;
    let client = Client::connect(host)?;
    Ok(client.image_request(&image))
}

/// An image Ito asked the plugin for, by the path that followed the plugin id in its
/// `ito://` URL.
///
/// # Errors
///
/// Fails when the path is not an image endpoint the plugin builds, or when Kavita refuses it.
pub fn image(host: &impl Host, path: &str) -> Result<Vec<u8>> {
    // Refuse the path before settings are read or any credential is used.
    Image::parse(path)?;
    Ok(Client::connect(host)?.image(path)?)
}

fn section(title: &str, entries: Vec<Manga>, listing: Option<Listing>) -> Option<HomeComponent> {
    if entries.is_empty() {
        return None;
    }
    Some(HomeComponent {
        title: Some(title.to_owned()),
        subtitle: None,
        value: HomeComponentValue::Scroller(entries, listing),
    })
}

/// Cards for a page of series. A card carries no details: opening it loads the whole series.
fn series_cards(series: &[SeriesDto], base: &str) -> Vec<Manga> {
    series
        .iter()
        .map(|series| mapping::series_to_manga(series, None, base))
        .collect()
}

fn page_result(page: Paged<SeriesDto>, base: &str) -> PageResult {
    let has_next_page = page.has_next();
    PageResult {
        entries: series_cards(&page.items, base),
        has_next_page,
    }
}
