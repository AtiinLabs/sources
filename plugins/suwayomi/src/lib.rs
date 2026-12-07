//! Read and manage a self-hosted [Suwayomi server](https://suwayomi.org) in Ito.
//!
//! Reader operations live in `service`, `search`, `home` and `catalog`, with source filters
//! in `filters`. Platform operations use `api19` for checked ownership and acknowledgments:
//! `sync` handles desired states, `actions` executes explicit operations, and `management`,
//! `preferences`, `trackers` and `backups` provide native server-management flows.
//!
//! `gql` and `auth` share all four authentication modes through the `host` seam. Settings
//! are read on every invocation; diagnostic settings actions never persist credentials.

use ito_rs::Result;
use ito_rs::controls::{
    OptionPage, OptionRequest, SearchCapabilities, SearchSuggestion, SettingsForm,
};
#[cfg(target_arch = "wasm32")]
use ito_rs::export_manga_plugin;
use ito_rs::models::manga::{Chapter, Manga, PageResult};
use ito_rs::models::{
    FilterItem, HomeLayout, Listing, Page, PluginImageRequest, SettingIssue, SettingsAction,
};
use ito_rs::provider::MangaProvider;

mod actions;
mod api19;
mod auth;
mod backups;
mod catalog;
mod dto;
mod error;
mod filters;
mod gql;
mod home;
mod host;
mod keys;
mod management;
mod mapping;
mod preferences;
mod queries;
mod search;
mod service;
mod settings;
mod sync;
mod trackers;

#[cfg(test)]
mod testing;

#[cfg(test)]
mod platform_tests;

#[cfg(test)]
mod live_tests;

#[cfg(test)]
mod management_tests;

use host::ItoHost;

/// The plugin, exported to Ito's runtime on wasm.
#[derive(Debug, Clone, Copy)]
pub struct Suwayomi;

impl MangaProvider for Suwayomi {
    const FEATURES: ito_rs::features::Features = ito_rs::features::Features::from_bits_retain(255);

    fn get_site_declaration() -> Result<ito_rs::site::SiteDeclaration> {
        Ok(api19::site())
    }

    fn get_sync_info() -> Result<ito_rs::sync::SyncInfo> {
        Ok(sync::info())
    }

    fn sync_push(request: ito_rs::sync::SyncPushRequest) -> Result<ito_rs::sync::SyncPushResponse> {
        Ok(sync::push(&ItoHost, &request)?)
    }

    fn sync_pull(request: ito_rs::sync::SyncPullRequest) -> Result<ito_rs::sync::SyncPullResponse> {
        Ok(sync::pull(&ItoHost, &request)?)
    }

    fn sync_categories() -> Result<Vec<ito_rs::sync::RemoteCategory>> {
        sync::categories(&gql::Client::connect(&ItoHost)?).map_err(Into::into)
    }

    fn get_actions(
        query: ito_rs::actions::ActionsQuery,
    ) -> Result<Vec<ito_rs::actions::ActionDescriptor>> {
        Ok(actions::list(&ItoHost, &query.target)?)
    }

    fn run_action(
        request: ito_rs::actions::ActionRequest,
    ) -> Result<ito_rs::actions::ActionResult> {
        Ok(actions::run(&ItoHost, request)?)
    }

    fn get_management() -> Result<ito_rs::pages::ManagementIndex> {
        Ok(management::index())
    }

    fn get_page(request: ito_rs::pages::PageRequest) -> Result<ito_rs::pages::ManagementPage> {
        Ok(management::page(&ItoHost, &request)?)
    }

    fn get_home() -> Result<HomeLayout> {
        Ok(home::home(&ItoHost)?)
    }

    fn get_settings_form() -> Result<SettingsForm> {
        Ok(settings::form())
    }

    fn get_settings_actions() -> Result<Vec<SettingsAction>> {
        Ok(vec![SettingsAction {
            id: service::TEST_CONNECTION.to_owned(),
            title: "Test connection".to_owned(),
            summary: Some(
                "Checks the server address and sign-in shown here. Nothing is saved.".to_owned(),
            ),
        }])
    }

    fn run_settings_action(action_id: &str) -> Result<String> {
        service::run_settings_action(&ItoHost, action_id)
    }

    fn validate_settings() -> Result<Vec<SettingIssue>> {
        settings::validate(&ItoHost)
    }

    fn get_search_capabilities() -> Result<SearchCapabilities> {
        Ok(search::capabilities(&ItoHost)?)
    }

    fn get_option_page(request: OptionRequest) -> Result<OptionPage> {
        Ok(catalog::option_page(&ItoHost, &request)?)
    }

    fn get_search_suggestions(query: &str) -> Result<Vec<SearchSuggestion>> {
        Ok(search::suggestions(&ItoHost, query))
    }

    fn get_manga_list(listing: Listing, page: i32) -> Result<PageResult> {
        Ok(service::manga_list(&ItoHost, &listing, page)?)
    }

    fn get_search_manga_list(
        query: &str,
        page: i32,
        filters: Vec<FilterItem>,
    ) -> Result<PageResult> {
        Ok(search::search(&ItoHost, query, page, &filters)?)
    }

    fn get_manga_update(manga: Manga, needs_details: bool, needs_chapters: bool) -> Result<Manga> {
        Ok(service::manga_update(
            &ItoHost,
            &manga,
            needs_details,
            needs_chapters,
        )?)
    }

    fn get_page_list(manga: Manga, chapter: Chapter) -> Result<Vec<Page>> {
        Ok(service::page_list(&ItoHost, &manga, &chapter)?)
    }

    fn mark_chapter_read(media_key: &str, chapter_key: &str) -> Result<()> {
        Ok(service::mark_chapter_read(
            &ItoHost,
            media_key,
            chapter_key,
        )?)
    }

    fn get_image_origins() -> Result<Vec<String>> {
        Ok(service::image_origins(&ItoHost)?)
    }

    fn get_image_request(path: &str) -> Result<PluginImageRequest> {
        Ok(service::image_request(&ItoHost, path)?)
    }
}

// The exported functions call host imports that only exist inside Ito's runtime, so they are
// built for wasm only; unit tests run on the host and never link them.
#[cfg(target_arch = "wasm32")]
export_manga_plugin!(Suwayomi);

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::controls::{validate_capabilities, validate_form};
    use serde_json::Value;

    fn manifest() -> Value {
        serde_json::from_str(include_str!("../manifest.json")).expect("manifest.json is valid JSON")
    }

    fn cargo_version() -> String {
        let cargo = include_str!("../Cargo.toml");
        let line = cargo
            .lines()
            .find(|line| line.starts_with("version = "))
            .expect("Cargo.toml has a version");
        line.trim_start_matches("version = ")
            .trim_matches('"')
            .to_owned()
    }

    #[test]
    fn covers_are_routed_by_the_id_ito_knows_the_plugin_by() {
        // Ito sends `ito://<id>/...` image loads to the plugin whose manifest has that id.
        assert_eq!(manifest()["id"], mapping::PLUGIN_ID);
        assert!(
            keys::cover_locator(keys::MangaId::new(1), 0)
                .starts_with(&format!("ito://{}/", manifest()["id"].as_str().unwrap()))
        );
    }

    #[test]
    fn the_manifest_and_the_crate_agree_on_the_version() {
        assert_eq!(manifest()["version"], cargo_version().as_str());
    }

    #[test]
    fn the_settings_form_is_offered_through_the_provider() {
        let form = Suwayomi::get_settings_form().expect("the plugin has a settings form");
        validate_form(&form).expect("the SDK accepts it");
        assert!(
            Suwayomi::get_settings().is_none(),
            "there is no legacy schema"
        );
        let ids: Vec<String> = form.controls().into_iter().map(|c| c.id).collect();
        assert_eq!(
            ids,
            [
                "server_url",
                "auth_mode",
                "username",
                "password",
                "languages",
                "pinned_sources",
                "show_nsfw",
                "page_format",
                "chapter_refresh"
            ]
        );
    }

    #[test]
    fn the_settings_screen_offers_only_the_connection_check() {
        let ids: Vec<String> = Suwayomi::get_settings_actions()
            .unwrap()
            .into_iter()
            .map(|action| action.id)
            .collect();
        assert_eq!(ids, [service::TEST_CONNECTION]);
    }

    #[test]
    fn unsupported_legacy_exports_stay_unsupported() {
        assert!(matches!(
            Suwayomi::get_chapter_editions(test_manga(), None, 10),
            Err(ito_rs::Error::Unsupported)
        ));
        assert!(matches!(
            Suwayomi::handle_image("ito://x"),
            Err(ito_rs::Error::Unsupported)
        ));
        assert!(matches!(
            Suwayomi::handle_url("https://x.test"),
            Err(ito_rs::Error::Unsupported)
        ));
    }

    fn test_manga() -> Manga {
        use ito_rs::models::manga::{ContentRating, Status, Viewer};
        Manga {
            key: "1.00000000".to_owned(),
            title: String::new(),
            authors: None,
            artist: None,
            description: None,
            tags: None,
            cover: None,
            url: None,
            status: Status::Unknown,
            content_rating: ContentRating::Safe,
            nsfw: 0,
            viewer: Viewer::Default,
            chapters: None,
            catalog: None,
        }
    }

    #[test]
    fn the_search_form_declared_to_the_sdk_matches_what_a_server_serves() {
        // The capabilities are validated where they are built; this pins that an empty
        // server (no categories) still gives a valid form.
        let host = testing::FakeHost::configured().graphql(
            &["query Categories"],
            r#"[{"data":{"categories":{"nodes":[]}}}]"#,
        );
        let form = search::capabilities(&host).unwrap();
        validate_capabilities(&form).unwrap();
    }
}
