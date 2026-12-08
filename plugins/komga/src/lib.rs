//! Komga for Ito: read a self-hosted [Komga](https://komga.org) server's libraries in the app,
//! keep reading progress and categories in step with it, and manage the server from Ito.
//!
//! The plugin has no configuration of its own. The user enters the server URL and an API key
//! (or a username and password) in the plugin's settings, and every call reads them afresh
//! from the host. The server URL is the user's declared server: Ito asks the user to approve it
//! before any sync, management page, action or image request reaches it. The modules, from the
//! outside in:
//!
//! - [`service`]: one function per reader `MangaProvider` method.
//! - [`sync`]: read state, page progress and collections as categories, pushed and pulled.
//! - [`actions`] and [`management`]: the actions and the Libraries, Collections, Read lists,
//!   Account and Server pages.
//! - [`account`]: the signed-in account's role, which gates administrator-only actions.
//! - [`api`]: Komga's REST endpoints, authenticated from the settings.
//! - [`mapping`]: Komga's series and books as Ito's titles, chapters and pages.
//! - [`dto`]: the JSON Komga sends.
//! - [`settings`], [`error`], [`time`]: the settings and auth, the sentences shown to the
//!   user, and timestamp parsing.
//! - [`host`]: the one seam to the Ito runtime, which lets the tests run without it.

use ito_rs::Result;
use ito_rs::controls::SettingsForm;
#[cfg(target_arch = "wasm32")]
use ito_rs::export_manga_plugin;
use ito_rs::features::Features;
use ito_rs::models::manga::{Chapter, Manga, PageResult};
use ito_rs::models::{
    FilterItem, HomeLayout, Listing, Page, PluginImageRequest, SettingIssue, SettingsAction,
};
use ito_rs::provider::MangaProvider;

pub mod account;
pub mod actions;
pub mod api;
pub mod dto;
pub mod epub;
pub mod error;
pub mod host;
pub mod management;
pub mod mapping;
pub mod service;
pub mod settings;
pub mod sync;
pub mod time;

#[cfg(test)]
mod testing;

#[cfg(test)]
mod platform_tests;

#[cfg(test)]
mod live_tests;

#[cfg(test)]
mod action_tests;

#[cfg(test)]
mod category_tests;

#[cfg(test)]
mod management_tests;

use host::ItoHost;

/// The settings action that checks the configured server without changing anything.
const TEST_CONNECTION: &str = service::TEST_CONNECTION;

pub struct Komga;

impl MangaProvider for Komga {
    const FEATURES: Features = Features::SYNC_PUSH
        .union(Features::SYNC_PULL)
        .union(Features::ACTIONS)
        .union(Features::PAGES)
        .union(Features::USER_ORIGIN)
        .union(Features::SYNC_CATEGORIES_SCOPED);

    fn get_site_declaration() -> Result<ito_rs::site::SiteDeclaration> {
        Ok(settings::site())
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
        Ok(sync::categories(&api::Client::connect(&ItoHost)?)?)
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
        service::home(&ItoHost)
    }

    fn get_settings_form() -> Result<SettingsForm> {
        Ok(settings::form())
    }

    fn get_settings_actions() -> Result<Vec<SettingsAction>> {
        Ok(vec![SettingsAction {
            id: TEST_CONNECTION.to_owned(),
            title: "Test connection".to_owned(),
            summary: Some(
                "Checks the server URL and sign-in shown here. Nothing is saved.".to_owned(),
            ),
        }])
    }

    fn run_settings_action(action_id: &str) -> Result<String> {
        service::run_settings_action(&ItoHost, action_id)
    }

    fn validate_settings() -> Result<Vec<SettingIssue>> {
        settings::validate(&ItoHost)
    }

    fn get_manga_list(listing: Listing, page: i32) -> Result<PageResult> {
        service::manga_list(&ItoHost, &listing, page)
    }

    fn get_search_manga_list(
        query: &str,
        page: i32,
        _filters: Vec<FilterItem>,
    ) -> Result<PageResult> {
        service::search(&ItoHost, query, page)
    }

    fn get_manga_update(manga: Manga, needs_details: bool, needs_chapters: bool) -> Result<Manga> {
        service::manga_update(&ItoHost, manga, needs_details, needs_chapters)
    }

    fn get_page_list(_manga: Manga, chapter: Chapter) -> Result<Vec<Page>> {
        service::page_list(&ItoHost, &chapter)
    }

    fn mark_chapter_read(_media_key: &str, chapter_key: &str) -> Result<()> {
        service::mark_chapter_read(&ItoHost, chapter_key)
    }

    fn get_image_origins() -> Result<Vec<String>> {
        service::image_origins(&ItoHost)
    }

    fn get_image_request(path: &str) -> Result<PluginImageRequest> {
        service::image_request(&ItoHost, path)
    }

    fn handle_image(url: &str) -> Result<Vec<u8>> {
        service::image(&ItoHost, url)
    }
}

// The exported functions call host imports that only exist inside Ito's runtime, so they are
// built for wasm only; unit tests run on the host and never link them.
#[cfg(target_arch = "wasm32")]
export_manga_plugin!(Komga);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn manifest() -> Value {
        serde_json::from_str(include_str!("../manifest.json")).expect("manifest.json is valid JSON")
    }

    #[test]
    fn the_plugin_offers_the_settings_screen_through_the_provider() {
        let form = Komga::get_settings_form().expect("the plugin has a settings form");
        let controls: Vec<_> = form.sections.iter().flat_map(|s| &s.controls).collect();
        assert_eq!(controls.len(), 4);
        assert_eq!(controls[0].id, "server_url");
    }

    #[test]
    fn the_settings_screen_offers_only_the_connection_check() {
        let ids: Vec<String> = Komga::get_settings_actions()
            .unwrap()
            .into_iter()
            .map(|action| action.id)
            .collect();
        assert_eq!(ids, [TEST_CONNECTION]);
    }

    #[test]
    fn the_manifest_opts_in_to_exactly_the_platform_features_the_plugin_exports() {
        let manifest = manifest();
        let declared: Vec<&str> = manifest["features"]
            .as_array()
            .expect("the manifest lists its features")
            .iter()
            .map(|name| name.as_str().unwrap())
            .collect();
        let exported: Vec<&str> = Features::NAMED
            .iter()
            .filter(|(_, feature)| Komga::FEATURES.contains(*feature))
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(declared, exported);
        assert_eq!(
            exported,
            [
                "sync_push",
                "sync_pull",
                "actions",
                "pages",
                "user_origin",
                "sync_categories_scoped"
            ]
        );
        // The platform APIs need Ito 1.9, and the manifest is the plugin's own version.
        assert_eq!(manifest["min_app_version"], "1.9.0");
        assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn the_provider_serves_every_declared_platform_export() {
        use ito_rs::wire::Envelope;
        Komga::get_site_declaration().unwrap().validate().unwrap();
        Komga::get_sync_info().unwrap().validate().unwrap();
        Komga::get_management().unwrap().validate().unwrap();
        // Komga has no library topic or bookmarks; the category topic maps onto collections.
        let info = Komga::get_sync_info().unwrap();
        assert_eq!(info.categories, ito_rs::sync::CategoryModel::Remote);
    }

    #[test]
    fn covers_are_routed_by_the_id_ito_knows_the_plugin_by() {
        // Ito sends `ito://<id>/...` image loads to the plugin whose manifest has that id.
        assert_eq!(manifest()["id"], mapping::PLUGIN_ID);
        assert!(
            mapping::cover_url("S")
                .starts_with(&format!("ito://{}/", manifest()["id"].as_str().unwrap()))
        );
    }
}
