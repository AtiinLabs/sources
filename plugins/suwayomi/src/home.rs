//! The home screen: library updates, continue reading, the library's categories and the
//! pinned sources.
//!
//! Home fails with the server's error instead of showing an empty screen: Ito offers to open
//! the plugin's settings, which is what a wrong address or sign-in needs.

use ito_rs::models::manga::Manga;
use ito_rs::models::shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile};
use ito_rs::models::{
    HomeComponent, HomeComponentValue, HomeLayout, LinkValue, Listing, MediaEntry,
};
use serde_json::json;

use crate::catalog::{in_pinned_order, pinned_operation};
use crate::dto::{CategoriesData, HistoryData, MangaNode, SourceNode, SourcesData, UpdatesData};
use crate::error::{Failure, Result};
use crate::gql::{Client, data_of};
use crate::host::Host;
use crate::keys::{ListingId, SourceId, SourceListing};
use crate::mapping;
use crate::queries;

/// Chapters read per page of history and updates.
pub const FEED_PAGE: usize = 50;
/// Titles on one shelf.
const SHELF_ITEMS: usize = 20;
/// The longest tile title, in bytes (the SDK's limit).
const MAX_TILE_BYTES: usize = 64;
/// Tiles in one group (the SDK's limit).
const MAX_TILES: usize = 40;

/// The home screen.
///
/// # Errors
/// [`Failure::NotConfigured`] without a server, or the first failure of the requests.
pub fn home<H: Host>(host: &H) -> Result<HomeLayout> {
    let client = Client::connect(host)?;
    let config = client.config();

    let mut operations = vec![
        queries::UPDATES.with(json!({ "first": FEED_PAGE, "offset": 0 })),
        queries::HISTORY.with(json!({ "first": FEED_PAGE, "offset": 0 })),
        queries::CATEGORIES.with(json!({})),
    ];
    let has_pinned = if let Some(pinned) = pinned_operation(config) {
        operations.push(pinned);
        true
    } else {
        false
    };
    let mut results = client.run_batch(&operations)?.into_iter();
    let mut next = || results.next().ok_or(Failure::Unreadable);
    let updates: UpdatesData = data_of(next()??)?;
    let history: HistoryData = data_of(next()??)?;
    let categories: CategoriesData = data_of(next()??)?;
    let sources: Vec<SourceNode> = if has_pinned {
        let data: SourcesData = data_of(next()??)?;
        in_pinned_order(&data.sources.nodes, config)
    } else {
        Vec::new()
    };

    let mut components = Vec::new();
    if let Some(shelf) = updates_shelf(&updates) {
        components.push(titled("Library updates", HomeComponentValue::Shelf(shelf)));
    }
    if let Some(shelf) = history_shelf(&history) {
        components.push(titled("Continue reading", HomeComponentValue::Shelf(shelf)));
    }
    components.push(titled(
        "Library",
        HomeComponentValue::Tiles(library_tiles(&categories)),
    ));
    let source_tiles = source_tiles(&sources);
    if !source_tiles.is_empty() {
        components.push(titled("Sources", HomeComponentValue::Tiles(source_tiles)));
    }
    Ok(HomeLayout { components })
}

fn titled(title: &str, value: HomeComponentValue) -> HomeComponent {
    HomeComponent {
        title: Some(title.to_owned()),
        subtitle: None,
        value,
    }
}

fn listing(id: &ListingId, name: &str) -> Listing {
    Listing {
        id: id.id(),
        name: name.to_owned(),
        kind: 0,
    }
}

/// Unread chapters, grouped by title in the order the server lists them (newest fetched
/// first), up to four chapters each.
fn updates_shelf(updates: &UpdatesData) -> Option<Shelf> {
    let mut grouped: Vec<(&MangaNode, Vec<ShelfUpdate>)> = Vec::new();
    for chapter in &updates.chapters.nodes {
        if let Some((_, found)) = grouped
            .iter_mut()
            .find(|(manga, _)| manga.id == chapter.manga.id)
        {
            found.push(mapping::shelf_update(chapter));
        } else if grouped.len() < SHELF_ITEMS {
            grouped.push((&chapter.manga, vec![mapping::shelf_update(chapter)]));
        }
    }
    let items = grouped
        .into_iter()
        .map(|(manga, found)| {
            found.into_iter().fold(
                ShelfItem::new(MediaEntry::Manga(mapping::card(manga))),
                ShelfItem::update,
            )
        })
        .collect();
    shelf(
        ShelfStyle::Updates,
        items,
        listing(&ListingId::Updates, "Library updates"),
    )
}

/// The titles read most recently, one item each.
fn history_shelf(history: &HistoryData) -> Option<Shelf> {
    let nodes: Vec<&MangaNode> = history
        .chapters
        .nodes
        .iter()
        .map(|chapter| &chapter.manga)
        .collect();
    let items = distinct_titles(nodes)
        .into_iter()
        .take(SHELF_ITEMS)
        .map(|manga| ShelfItem::new(MediaEntry::Manga(manga)))
        .collect();
    shelf(
        ShelfStyle::Posters,
        items,
        listing(&ListingId::History, "Continue reading"),
    )
}

fn shelf(style: ShelfStyle, items: Vec<ShelfItem>, see_all: Listing) -> Option<Shelf> {
    (!items.is_empty()).then(|| Shelf::new(style, items).listing(see_all))
}

/// One card per title, in order.
pub fn distinct_titles(nodes: Vec<&MangaNode>) -> Vec<Manga> {
    let mut seen: Vec<i32> = Vec::new();
    let mut titles = Vec::new();
    for node in nodes {
        if !seen.contains(&node.id) {
            seen.push(node.id);
            titles.push(mapping::card(node));
        }
    }
    titles
}

fn tile(title: &str, id: &ListingId, name: &str) -> Tile {
    Tile::new(
        mapping::truncate(title, MAX_TILE_BYTES),
        LinkValue::Listing(listing(id, name)),
    )
}

/// The whole library, each category and the titles in none.
fn library_tiles(categories: &CategoriesData) -> Vec<Tile> {
    let mut tiles = vec![tile("All", &ListingId::Library, "Library")];
    tiles.extend(
        categories
            .categories
            .nodes
            .iter()
            // Category 0 is the server's virtual "Default": the titles in no category, which
            // the last tile lists.
            .filter(|category| category.id > 0)
            .take(MAX_TILES - 2)
            .map(|category| {
                let name = category.name.trim();
                let name = if name.is_empty() { "Unnamed" } else { name };
                tile(name, &ListingId::LibraryCategory(category.id), name)
            }),
    );
    tiles.push(tile(
        "Uncategorised",
        &ListingId::LibraryNone,
        "Uncategorised",
    ));
    tiles
}

/// Popular, and latest where the source has it, for each pinned source.
fn source_tiles(sources: &[SourceNode]) -> Vec<Tile> {
    let mut tiles = Vec::new();
    for source in sources {
        let Some(id) = SourceId::parse(&source.id) else {
            continue;
        };
        let name = source.display_name.trim();
        let kinds = [
            (SourceListing::Popular, "Popular"),
            (SourceListing::Latest, "Latest"),
        ];
        for (kind, label) in kinds {
            if kind == SourceListing::Latest && !source.supports_latest {
                continue;
            }
            tiles.push(tile(
                &format!("{name} · {label}"),
                &ListingId::Source {
                    id: id.clone(),
                    kind,
                },
                name,
            ));
        }
    }
    tiles.truncate(MAX_TILES);
    tiles
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeHost, fixtures, message};
    use ito_rs::catalog::validate_home;

    fn array_of(parts: &[&str]) -> String {
        format!(
            "[{}]",
            parts.iter().map(|p| p.trim()).collect::<Vec<_>>().join(",")
        )
    }

    fn host() -> FakeHost {
        FakeHost::configured().graphql(
            &["query Updates", "query History", "query Categories"],
            array_of(&[
                fixtures::UPDATES_PAGE,
                fixtures::HISTORY_PAGE,
                fixtures::CATEGORIES,
            ]),
        )
    }

    fn component<'a>(layout: &'a HomeLayout, title: &str) -> &'a HomeComponent {
        layout
            .components
            .iter()
            .find(|component| component.title.as_deref() == Some(title))
            .unwrap_or_else(|| panic!("no {title} component"))
    }

    #[test]
    fn home_is_one_batched_request_and_passes_the_sdks_limits() {
        let host = host();
        let layout = home(&host).unwrap();
        validate_home(&layout).expect("the SDK accepts the layout");
        assert_eq!(
            host.operations(),
            ["query Updates", "query History", "query Categories"]
        );
        let titles: Vec<&str> = layout
            .components
            .iter()
            .filter_map(|component| component.title.as_deref())
            .collect();
        assert_eq!(titles, ["Library updates", "Continue reading", "Library"]);
    }

    #[test]
    fn library_updates_group_unread_chapters_by_title() {
        let layout = home(&host()).unwrap();
        let HomeComponentValue::Shelf(shelf) = &component(&layout, "Library updates").value else {
            panic!("a shelf");
        };
        assert_eq!(shelf.style, ShelfStyle::Updates);
        assert_eq!(
            shelf.listing.as_ref().map(|l| l.id.as_str()),
            Some("updates")
        );
        // Seven unread chapters across Alpha (3), Beta (3) and Gamma (1): three titles.
        assert_eq!(shelf.items.len(), 3);
        let alpha = shelf
            .items
            .iter()
            .find(|item| item.entry.key().starts_with("1."))
            .unwrap();
        assert_eq!(alpha.updates.len(), 3);
        assert_eq!(
            alpha.updates[0].title.as_deref(),
            Some("Chapter 10 - Finale")
        );
        assert_eq!(alpha.updates[0].number, Some(10.0));
        assert!(shelf.items.iter().all(|item| item.updates.len() <= 4));
    }

    #[test]
    fn continue_reading_has_one_item_per_title() {
        let layout = home(&host()).unwrap();
        let HomeComponentValue::Shelf(shelf) = &component(&layout, "Continue reading").value else {
            panic!("a shelf");
        };
        assert_eq!(shelf.style, ShelfStyle::Posters);
        assert_eq!(shelf.items.len(), 1, "three chapters of Beta");
        assert_eq!(
            shelf.listing.as_ref().map(|l| l.id.as_str()),
            Some("history")
        );
    }

    #[test]
    fn the_library_tiles_link_to_every_category_and_the_uncategorised_titles() {
        let layout = home(&host()).unwrap();
        let HomeComponentValue::Tiles(tiles) = &component(&layout, "Library").value else {
            panic!("tiles");
        };
        let described: Vec<(String, String)> = tiles
            .iter()
            .map(|tile| {
                let LinkValue::Listing(listing) = &tile.value else {
                    panic!("a listing link");
                };
                (tile.title.clone(), listing.id.clone())
            })
            .collect();
        assert_eq!(
            described,
            [
                ("All".to_owned(), "library".to_owned()),
                ("Reading Now".to_owned(), "library:cat:1".to_owned()),
                ("Favorites".to_owned(), "library:cat:2".to_owned()),
                ("Uncategorised".to_owned(), "library:none".to_owned()),
            ]
        );
        for tile in tiles {
            let LinkValue::Listing(listing) = &tile.value else {
                panic!()
            };
            ListingId::parse(&listing.id).expect("every tile id parses back");
        }
    }

    #[test]
    fn pinned_sources_get_popular_and_latest_tiles() {
        let host = FakeHost::configured()
            .setting("pinned_sources", r#"["0","2499283573021220255"]"#)
            .graphql(
                &["query Updates", "query SourcesById"],
                array_of(&[
                    fixtures::UPDATES_PAGE,
                    fixtures::HISTORY_PAGE,
                    fixtures::CATEGORIES,
                    fixtures::SOURCES,
                ]),
            );
        let layout = home(&host).unwrap();
        validate_home(&layout).unwrap();
        let HomeComponentValue::Tiles(tiles) = &component(&layout, "Sources").value else {
            panic!("tiles");
        };
        let titles: Vec<&str> = tiles.iter().map(|tile| tile.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Local source · Popular",
                "Local source · Latest",
                "MangaDex (EN) · Popular",
                "MangaDex (EN) · Latest"
            ]
        );
        let LinkValue::Listing(listing) = &tiles[2].value else {
            panic!()
        };
        assert_eq!(listing.id, "src:2499283573021220255:popular");
    }

    #[test]
    fn empty_feeds_leave_only_the_library_tiles() {
        let empty = r#"{"data":{"chapters":{"totalCount":0,"nodes":[]}}}"#;
        let host = FakeHost::configured().graphql(
            &["query Updates"],
            array_of(&[empty, empty, fixtures::CATEGORIES]),
        );
        let layout = home(&host).unwrap();
        validate_home(&layout).unwrap();
        assert_eq!(layout.components.len(), 1);
    }

    #[test]
    fn long_titles_and_many_categories_stay_within_the_tile_limits() {
        let nodes: Vec<String> = (1..=60)
            .map(|n| format!(r#"{{"id":{n},"name":"{}"}}"#, "é".repeat(60)))
            .collect();
        let categories = format!(
            r#"{{"data":{{"categories":{{"nodes":[{}]}}}}}}"#,
            nodes.join(",")
        );
        let empty = r#"{"data":{"chapters":{"totalCount":0,"nodes":[]}}}"#;
        let host = FakeHost::configured()
            .graphql(&["query Updates"], array_of(&[empty, empty, &categories]));
        let layout = home(&host).unwrap();
        validate_home(&layout).expect("at most 40 tiles of at most 64 bytes");
        let HomeComponentValue::Tiles(tiles) = &component(&layout, "Library").value else {
            panic!();
        };
        assert_eq!(tiles.len(), 40);
        assert!(tiles.iter().all(|tile| tile.title.len() <= 64));
    }

    #[test]
    fn many_unread_chapters_make_at_most_twenty_items() {
        let nodes: Vec<String> = (1..=45)
            .map(|n| {
                format!(
                    r#"{{"id":{n},"name":"Ch {n}","chapterNumber":{n}.0,"uploadDate":"1795322351000","fetchedAt":"1","manga":{{"id":{n},"sourceId":"0","url":"u{n}","title":"T{n}","thumbnailUrl":"/x","thumbnailUrlLastFetched":"0","source":{{"contentWarning":"SAFE"}}}}}}"#
                )
            })
            .collect();
        let updates = format!(
            r#"{{"data":{{"chapters":{{"totalCount":45,"nodes":[{}]}}}}}}"#,
            nodes.join(",")
        );
        let empty = r#"{"data":{"chapters":{"totalCount":0,"nodes":[]}}}"#;
        let host = FakeHost::configured().graphql(
            &["query Updates"],
            array_of(&[&updates, empty, fixtures::CATEGORIES]),
        );
        let layout = home(&host).unwrap();
        validate_home(&layout).unwrap();
        let HomeComponentValue::Shelf(shelf) = &component(&layout, "Library updates").value else {
            panic!();
        };
        assert_eq!(shelf.items.len(), 20);
    }

    #[test]
    fn home_fails_with_the_servers_error_not_an_empty_screen() {
        let host = FakeHost::configured().graphql(
            &["query Updates"],
            array_of(&[
                fixtures::UPDATES_PAGE,
                fixtures::ERR_VALIDATION,
                fixtures::CATEGORIES,
            ]),
        );
        assert_eq!(
            message(home(&host).unwrap_err()),
            crate::error::UNSUPPORTED_VERSION
        );
        assert_eq!(
            message(home(&FakeHost::new()).unwrap_err()),
            crate::error::NOT_CONFIGURED
        );
    }
}
