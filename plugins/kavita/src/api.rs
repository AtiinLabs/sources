//! Kavita's REST API: one operation per endpoint the plugin uses.
//!
//! A [`Client`] is built per operation from the current settings (see [`Client::connect`]),
//! so it never holds on to a stale server URL or credential. Requests carry the account's auth
//! key in `x-api-key`. A server that refuses the key is asked to trade it for a JWT instead
//! (`POST /api/Plugin/authenticate`), which older Kavita releases require; a username and
//! password are traded for the account's key once and the key is remembered (see
//! [`crate::session`]).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;

use ito_rs::models::PluginImageRequest;
use ito_rs::net::NetResponse;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::dto::{
    AccountDto, AuthKeyDto, AuthKeyExpiryDto, ChapterDto, ChapterInfoDto, CollectionDto, JobDto,
    LibraryDto, LoginDto, Paged, Pagination, ReadingListDto, ReadingListItemDto,
    RecentlyUpdatedDto, SeriesDetailDto, SeriesDto, SeriesMetadataDto, ServerInfoDto,
    ServerStatsDto,
};
use crate::error::{self, Failure, Result};
use crate::host::{Host, HttpRequest, Method};
use crate::image::{Image, encode_component};
use crate::session;
use crate::settings::{AuthKind, Credentials, Settings};

/// How many series a listing, a search page or a home section holds.
pub const PAGE_SIZE: i32 = 20;

/// Items fetched per request when a whole list is needed.
const BULK_PAGE_SIZE: i32 = 500;

/// The most pages a complete listing follows before giving up, so a server that never says
/// it is done cannot keep the plugin asking.
const MAX_BULK_PAGES: i64 = 200;

/// `Accept` for covers and pages: the formats iOS decodes, then anything else Kavita serves.
pub const IMAGE_ACCEPT: &str = "image/jpeg,image/png,image/webp,image/*";

/// The name Kavita shows for this client when an auth key is traded for a JWT.
const PLUGIN_NAME: &str = "Ito";

/// Where a chapter sits in Kavita's hierarchy: progress is saved against all three ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChapterPlace {
    pub series_id: i64,
    pub volume_id: i64,
    pub library_id: i64,
}

/// Which reading lists to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sharing {
    /// Only the signed-in user's own lists.
    OwnOnly,
    /// The user's own lists and the promoted lists other users shared.
    WithShared,
}

/// Which series to list.
pub enum SeriesQuery<'a> {
    /// Every series the account can see, by name.
    All,
    /// One library's series, by name.
    Library(i64),
    /// Series whose name contains the text, by name.
    Search(&'a str),
}

/// A job Kavita queues for a whole library. Each needs an administrator account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryJob {
    /// Looks for new, changed and removed files.
    Scan,
    /// Re-reads every file, changed or not.
    ForceScan,
    /// Re-reads every series' metadata and covers.
    RefreshMetadata,
    /// Re-reads every series' metadata and covers even where nothing changed.
    ForceRefreshMetadata,
}

/// A job Kavita queues for one series. Each needs an administrator account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesJob {
    /// Looks for new, changed and removed files of the series.
    Scan,
    /// Re-reads the series' metadata and covers.
    RefreshMetadata,
    /// Re-analyzes the series' files.
    Analyze,
}

impl SeriesJob {
    fn endpoint(self) -> &'static str {
        match self {
            SeriesJob::Scan => "scan",
            SeriesJob::RefreshMetadata => "refresh-metadata",
            SeriesJob::Analyze => "analyze",
        }
    }
}

/// A job that runs on the whole server. Each needs an administrator account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerJob {
    /// Scans every library.
    ScanAll,
    /// Re-analyzes every file.
    AnalyzeFiles,
    /// Empties Kavita's cache directory.
    ClearCache,
    /// Removes temporary files and stale records.
    Cleanup,
    /// Backs up the database.
    Backup,
}

/// Where a request is in proving who it is.
#[derive(Default)]
struct State {
    /// The auth key requests carry.
    key: String,
    /// A JWT, once the server has refused the key and traded it for one.
    bearer: Option<String>,
    /// Whether this client already signed in, so a second 401 is a real refusal.
    signed_in: bool,
}

pub struct Client<'h, H: Host> {
    host: &'h H,
    base: String,
    credentials: Credentials,
    state: RefCell<State>,
}

// The credentials and the key must never reach a log or a failed assertion.
impl<H: Host> fmt::Debug for Client<'_, H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("auth", &self.credentials.kind())
            .finish_non_exhaustive()
    }
}

impl<'h, H: Host> Client<'h, H> {
    /// A client for the server in the current settings, or the sentence that tells the user
    /// what to configure. A username and password with no remembered key sign in here.
    ///
    /// # Errors
    ///
    /// Fails when the server URL or the credentials are not set, when a username and password
    /// are rejected, or when the server cannot be reached.
    pub fn connect(host: &'h H) -> Result<Self> {
        let Settings {
            server_url,
            credentials,
        } = match Settings::load(host) {
            Ok(settings) => settings,
            Err(failure) => {
                // A cleared sign-in must not leave the account's key behind.
                if matches!(failure, Failure::MissingCredentials) {
                    session::forget_stale_key(host);
                }
                return Err(failure);
            }
        };
        let client = Self {
            host,
            base: server_url,
            credentials,
            state: RefCell::new(State::default()),
        };
        match &client.credentials {
            Credentials::ApiKey(key) => {
                // The key of an earlier sign-in is of no use now, and must not linger.
                session::forget_stale_key(host);
                client.state.borrow_mut().key.clone_from(key);
            }
            Credentials::Password { .. } => match client.remembered_key() {
                Some(key) => client.state.borrow_mut().key = key,
                None => client.sign_in()?,
            },
        }
        Ok(client)
    }

    /// The server URL, without a trailing slash.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// How the user proved who they are.
    pub fn auth_kind(&self) -> AuthKind {
        self.credentials.kind()
    }

    fn binding(&self) -> Option<String> {
        match &self.credentials {
            Credentials::Password { username, .. } => Some(session::binding(&self.base, username)),
            Credentials::ApiKey(_) => None,
        }
    }

    fn remembered_key(&self) -> Option<String> {
        session::remembered_key(self.host, &self.binding()?)
    }

    /// Trades the username and password for the account's key and remembers it.
    fn sign_in(&self) -> Result<()> {
        let Credentials::Password { username, password } = &self.credentials else {
            return Err(error::unreadable_response());
        };
        let body = serde_json::to_vec(&json!({ "username": username, "password": password }))
            .map_err(error::unencodable_request)?;
        let response = self.transmit(
            Method::Post,
            &format!("{}/api/Account/login", self.base),
            "application/json",
            Vec::new(),
            Some(body),
        )?;
        error::check_status(response.status, self.auth_kind())?;
        let login: LoginDto = parse(&response)?;
        if login.api_key.is_empty() {
            return Err(error::unreadable_response());
        }
        if let Some(binding) = self.binding() {
            session::remember_key(self.host, &binding, &login.api_key);
        }
        let mut state = self.state.borrow_mut();
        state.key = login.api_key;
        state.signed_in = true;
        Ok(())
    }

    /// Trades the API key for a JWT, which servers that predate `x-api-key` require. `false`
    /// when the server refuses the key too.
    fn exchange(&self) -> Result<bool> {
        let key = encode_component(&self.state.borrow().key);
        let response = self.transmit(
            Method::Post,
            &format!(
                "{}/api/Plugin/authenticate?apiKey={key}&pluginName={PLUGIN_NAME}",
                self.base
            ),
            "application/json",
            Vec::new(),
            None,
        )?;
        if response.status != 200 {
            return Ok(false);
        }
        let login: LoginDto = parse(&response)?;
        if login.token.is_empty() {
            return Ok(false);
        }
        self.state.borrow_mut().bearer = Some(login.token);
        Ok(true)
    }

    /// Reacts to a 401: asks again with a new key or a JWT. `true` means the request is worth
    /// repeating once.
    fn recover(&self) -> Result<bool> {
        match &self.credentials {
            Credentials::Password { .. } => {
                if self.state.borrow().signed_in {
                    return Ok(false);
                }
                session::forget_key(self.host);
                self.sign_in()?;
                Ok(true)
            }
            Credentials::ApiKey(_) => {
                if self.state.borrow().bearer.is_some() {
                    return Ok(false);
                }
                self.exchange()
            }
        }
    }

    fn auth_headers(&self) -> Vec<(String, String)> {
        let state = self.state.borrow();
        match &state.bearer {
            Some(token) => vec![("Authorization".to_owned(), format!("Bearer {token}"))],
            None => vec![("x-api-key".to_owned(), state.key.clone())],
        }
    }

    // ---- account and server ------------------------------------------------------------------

    /// The signed-in account.
    pub fn account(&self) -> Result<AccountDto> {
        self.get_json("/api/Account")
    }

    /// The account's auth keys by name and dates; a key's value is never read.
    pub fn auth_keys(&self) -> Result<Vec<AuthKeyDto>> {
        self.get_json("/api/Account/auth-keys")
    }

    /// When the API key in the settings stops working, if it ever does.
    pub fn auth_key_expiry(&self) -> Result<Option<String>> {
        let response = self.execute_response(
            Method::Get,
            "/api/Plugin/authkey-expires",
            "application/json",
            None,
        )?;
        // Servers that predate auth keys have no such endpoint.
        if matches!(response.status, 400 | 404) {
            return Ok(None);
        }
        error::check_status(response.status, self.auth_kind())?;
        let expiry: AuthKeyExpiryDto = parse(&response)?;
        Ok(Some(expiry.expires_at).filter(|at| !at.is_empty()))
    }

    /// The version Kavita reports; administrators only.
    pub fn server_info(&self) -> Result<ServerInfoDto> {
        self.admin_json("/api/Server/server-info-slim")
    }

    /// Counts of what the server holds; administrators only.
    pub fn server_stats(&self) -> Result<ServerStatsDto> {
        self.admin_json("/api/Stats/server/stats")
    }

    /// The recurring background jobs; administrators only.
    pub fn server_jobs(&self) -> Result<Vec<JobDto>> {
        self.admin_json("/api/Server/jobs")
    }

    pub fn libraries(&self) -> Result<Vec<LibraryDto>> {
        self.get_json("/api/Library/libraries")
    }

    // ---- series ------------------------------------------------------------------------------

    /// One page of series. `page` is 1-based, as Ito counts and as Kavita counts.
    pub fn series_page(
        &self,
        query: SeriesQuery<'_>,
        page: i32,
        size: i32,
    ) -> Result<Paged<SeriesDto>> {
        let statements = match query {
            SeriesQuery::All => json!([]),
            SeriesQuery::Library(id) => {
                json!([{ "comparison": 0, "field": 19, "value": id.to_string() }])
            }
            SeriesQuery::Search(text) => {
                json!([{ "comparison": 7, "field": 1, "value": text }])
            }
        };
        let body = json!({
            "combination": 1,
            "statements": statements,
            "sortOptions": { "sortField": 1, "isAscending": true },
        });
        self.post_paged(
            &format!(
                "/api/Series/all-v2?PageNumber={}&PageSize={size}",
                page.max(1)
            ),
            Some(&body),
            size,
        )
    }

    pub fn series(&self, id: i64) -> Result<SeriesDto> {
        self.get_json(&format!("/api/Series/{id}"))
    }

    pub fn series_metadata(&self, id: i64) -> Result<SeriesMetadataDto> {
        self.get_json(&format!("/api/Series/metadata?seriesId={id}"))
    }

    /// Every volume, chapter and special of a series, with the signed-in user's progress.
    pub fn series_detail(&self, id: i64) -> Result<SeriesDetailDto> {
        self.get_json(&format!("/api/Series/series-detail?seriesId={id}"))
    }

    /// Series the user is partway through, with the next chapter to read.
    pub fn on_deck(&self, size: i32) -> Result<Paged<SeriesDto>> {
        self.post_paged(
            &format!("/api/Series/on-deck?PageNumber=1&PageSize={size}"),
            None,
            size,
        )
    }

    pub fn recently_added(&self, size: i32) -> Result<Paged<SeriesDto>> {
        self.post_paged(
            &format!("/api/Series/recently-added-v2?PageNumber=1&PageSize={size}"),
            Some(&json!({})),
            size,
        )
    }

    /// Series that gained chapters lately, newest first.
    pub fn recently_updated(&self) -> Result<Vec<RecentlyUpdatedDto>> {
        parse(&self.execute(
            Method::Post,
            "/api/Series/recently-updated-series",
            "application/json",
            None,
        )?)
    }

    // ---- reading -----------------------------------------------------------------------------

    pub fn chapter(&self, id: i64) -> Result<ChapterDto> {
        self.get_json(&format!("/api/Chapter?chapterId={id}"))
    }

    /// Which series and volume a chapter belongs to, and how many pages it has.
    ///
    /// Kavita extracts and caches the chapter's images to answer this, so it is for listing a
    /// chapter's pages, where that work is wanted, and for nothing else. Everything else finds
    /// a chapter's place in [`Client::series_detail`] and [`Client::series`].
    pub fn chapter_info(&self, id: i64) -> Result<ChapterInfoDto> {
        self.get_json(&format!("/api/Reader/chapter-info?chapterId={id}"))
    }

    /// Sets how many pages of a chapter are read: a chapter of `n` pages is complete at `n`.
    pub fn save_progress(&self, place: ChapterPlace, chapter_id: i64, page: i64) -> Result<()> {
        self.acknowledge(
            "/api/Reader/progress",
            &json!({
                "volumeId": place.volume_id,
                "chapterId": chapter_id,
                "pageNum": page,
                "seriesId": place.series_id,
                "libraryId": place.library_id,
            }),
        )
    }

    /// Completes a chapter for the signed-in user.
    pub fn mark_chapter_read(&self, series_id: i64, chapter_id: i64) -> Result<()> {
        self.acknowledge(
            "/api/Reader/mark-chapter-read",
            &json!({ "seriesId": series_id, "chapterId": chapter_id }),
        )
    }

    /// Resets chapters to unread for the signed-in user.
    pub fn mark_chapters_unread(&self, series_id: i64, chapter_ids: &[i64]) -> Result<()> {
        self.acknowledge(
            "/api/Reader/mark-multiple-unread",
            &json!({ "seriesId": series_id, "volumeIds": [], "chapterIds": chapter_ids }),
        )
    }

    /// Completes every chapter of a series for the signed-in user.
    pub fn mark_series_read(&self, series_id: i64) -> Result<()> {
        self.acknowledge("/api/Reader/mark-read", &json!({ "seriesId": series_id }))
    }

    /// Resets every chapter of a series to unread for the signed-in user.
    pub fn mark_series_unread(&self, series_id: i64) -> Result<()> {
        self.acknowledge("/api/Reader/mark-unread", &json!({ "seriesId": series_id }))
    }

    /// One page of an EPUB as the HTML fragment Kavita renders for its own reader.
    pub fn book_page(&self, chapter_id: i64, page: i64) -> Result<String> {
        let response = self.execute(
            Method::Get,
            &format!("/api/Book/{chapter_id}/book-page?page={page}"),
            "text/html,application/xhtml+xml",
            None,
        )?;
        String::from_utf8(response.body).map_err(|_| error::unreadable_response())
    }

    // ---- collections -------------------------------------------------------------------------

    /// The collections the signed-in user owns: the only ones they can change.
    pub fn owned_collections(&self) -> Result<Vec<CollectionDto>> {
        self.get_json("/api/Collection?ownedOnly=true")
    }

    /// The collections the user owns and the promoted ones others share.
    pub fn visible_collections(&self) -> Result<Vec<CollectionDto>> {
        self.get_json("/api/Collection?ownedOnly=false")
    }

    pub fn collection(&self, id: i64) -> Result<CollectionDto> {
        self.get_json(&format!("/api/Collection/single?collectionId={id}"))
    }

    /// The owned collections a series is in.
    pub fn owned_collections_of(&self, series_id: i64) -> Result<Vec<CollectionDto>> {
        self.get_json(&format!(
            "/api/Collection/all-series?seriesId={series_id}&ownedOnly=true"
        ))
    }

    /// One page of a collection's visible series.
    pub fn collection_series_page(
        &self,
        id: i64,
        page: i32,
        size: i32,
    ) -> Result<Paged<SeriesDto>> {
        self.get_paged(
            &format!(
                "/api/Series/series-by-collection?collectionId={id}&PageNumber={}&PageSize={size}",
                page.max(1)
            ),
            size,
        )
    }

    /// Every visible series of a collection, or an error: a membership snapshot that claims to
    /// be complete must be.
    pub fn collection_series_ids(&self, id: i64) -> Result<HashSet<i64>> {
        self.complete(|page| self.collection_series_page(id, page, BULK_PAGE_SIZE))
    }

    /// Adds a series to a collection. Kavita merges: members already in it stay, and adding one
    /// that is already there changes nothing.
    pub fn add_to_collection(&self, id: i64, title: &str, series_id: i64) -> Result<()> {
        self.acknowledge(
            "/api/Collection/update-for-series",
            &json!({ "collectionTagId": id, "collectionTagTitle": title, "seriesIds": [series_id] }),
        )
    }

    /// Removes one series from a collection and leaves every other member alone. Removing a
    /// collection's last series makes Kavita delete the collection.
    pub fn remove_from_collection(&self, id: i64, title: &str, series_id: i64) -> Result<()> {
        self.acknowledge(
            "/api/Collection/update-series",
            &json!({
                "tag": { "id": id, "title": title, "summary": "", "promoted": false, "coverImageLocked": false },
                "seriesIdsToRemove": [series_id],
            }),
        )
    }

    // ---- want to read ------------------------------------------------------------------------

    pub fn is_wanted(&self, series_id: i64) -> Result<bool> {
        self.get_json(&format!("/api/want-to-read?seriesId={series_id}"))
    }

    /// One page of the user's Want to Read list.
    pub fn want_to_read_page(&self, page: i32, size: i32) -> Result<Paged<SeriesDto>> {
        self.post_paged(
            &format!(
                "/api/want-to-read/v2?PageNumber={}&PageSize={size}",
                page.max(1)
            ),
            Some(&json!({})),
            size,
        )
    }

    /// Every series on the user's Want to Read list, or an error.
    pub fn want_to_read_ids(&self) -> Result<HashSet<i64>> {
        self.complete(|page| self.want_to_read_page(page, BULK_PAGE_SIZE))
    }

    /// Adds series to Want to Read. Kavita answers 500 for an id that names no series, so
    /// callers read the series first.
    pub fn want(&self, series_id: i64) -> Result<()> {
        self.acknowledge(
            "/api/want-to-read/add-series",
            &json!({ "seriesIds": [series_id] }),
        )
    }

    pub fn unwant(&self, series_id: i64) -> Result<()> {
        self.acknowledge(
            "/api/want-to-read/remove-series",
            &json!({ "seriesIds": [series_id] }),
        )
    }

    // ---- reading lists -----------------------------------------------------------------------

    /// One page of reading lists: the user's own and, when asked, promoted ones.
    pub fn reading_lists_page(
        &self,
        page: i32,
        size: i32,
        sharing: Sharing,
    ) -> Result<Paged<ReadingListDto>> {
        let include_promoted = sharing == Sharing::WithShared;
        self.post_paged(
            &format!(
                "/api/ReadingList/lists?PageNumber={}&PageSize={size}&includePromoted={include_promoted}&sortByLastModified=false",
                page.max(1)
            ),
            None,
            size,
        )
    }

    pub fn reading_list(&self, id: i64) -> Result<ReadingListDto> {
        self.get_json(&format!("/api/ReadingList?readingListId={id}"))
    }

    /// Every item of a reading list, in order.
    pub fn reading_list_items(&self, id: i64) -> Result<Vec<ReadingListItemDto>> {
        self.get_json(&format!("/api/ReadingList/items?readingListId={id}"))
    }

    /// Appends every chapter of a series to a reading list.
    pub fn add_series_to_reading_list(&self, list_id: i64, series_id: i64) -> Result<()> {
        self.acknowledge(
            "/api/ReadingList/update-by-series",
            &json!({ "seriesId": series_id, "readingListId": list_id }),
        )
    }

    // ---- jobs --------------------------------------------------------------------------------

    /// Asks Kavita to run a job on a library. It only says the job was queued, not that it ran;
    /// it answers 200 for a library that does not exist too, so callers read the library first.
    pub fn queue_library_job(&self, library_id: i64, job: LibraryJob) -> Result<()> {
        let (endpoint, force) = match job {
            LibraryJob::Scan => ("scan", false),
            LibraryJob::ForceScan => ("scan", true),
            LibraryJob::RefreshMetadata => ("refresh-metadata", false),
            LibraryJob::ForceRefreshMetadata => ("refresh-metadata", true),
        };
        let extra = if endpoint == "refresh-metadata" {
            "&forceColorscape=false"
        } else {
            ""
        };
        self.queue(
            &format!("/api/Library/{endpoint}?libraryId={library_id}&force={force}{extra}"),
            None,
        )
    }

    /// Asks Kavita to run a job on a series; queued, not finished, and administrators only.
    /// Kavita answers 200 for a series that does not exist too.
    pub fn queue_series_job(&self, library_id: i64, series_id: i64, job: SeriesJob) -> Result<()> {
        self.queue(
            &format!("/api/Series/{}", job.endpoint()),
            Some(&json!({
                "libraryId": library_id,
                "seriesId": series_id,
                "forceUpdate": false,
                "forceColorscape": false,
            })),
        )
    }

    /// Asks Kavita to run a server-wide job; queued, not finished, and administrators only.
    pub fn queue_server_job(&self, job: ServerJob) -> Result<()> {
        let path = match job {
            ServerJob::ScanAll => "/api/Library/scan-all?force=false",
            ServerJob::AnalyzeFiles => "/api/Server/analyze-files",
            ServerJob::ClearCache => "/api/Server/clear-cache",
            ServerJob::Cleanup => "/api/Server/cleanup",
            ServerJob::Backup => "/api/Server/backup-db",
        };
        self.queue(path, None)
    }

    fn queue(&self, path: &str, body: Option<&Value>) -> Result<()> {
        let body = body
            .map(|body| serde_json::to_vec(body).map_err(error::unencodable_request))
            .transpose()?;
        let response = self.execute_response(Method::Post, path, "application/json", body)?;
        error::check_admin_acknowledged(response.status, self.auth_kind())
    }

    // ---- images ------------------------------------------------------------------------------

    /// What Ito's image loader needs for `image`: the server URL carrying the key Kavita's
    /// image endpoints require, and the formats to accept. The URL is a transient descriptor
    /// that is never stored or logged; the locator in page and cover metadata has no key.
    pub fn image_request(&self, image: &Image) -> PluginImageRequest {
        PluginImageRequest {
            url: self.image_url(image),
            headers: Some(HashMap::from([(
                "Accept".to_owned(),
                IMAGE_ACCEPT.to_owned(),
            )])),
        }
    }

    fn image_url(&self, image: &Image) -> String {
        format!(
            "{}/{}&apiKey={}",
            self.base,
            image.path(),
            encode_component(&self.state.borrow().key)
        )
    }

    /// Fetches an image by the path that follows the plugin id in its `ito://` locator. See
    /// [`Image::parse`] for what is accepted.
    pub fn image(&self, path: &str) -> Result<Vec<u8>> {
        let image = Image::parse(path)?;
        let mut response = self.fetch_image(&image)?;
        // A key the account no longer has: a signed-in account asks again, once.
        if response.status == 401
            && matches!(self.credentials, Credentials::Password { .. })
            && !self.state.borrow().signed_in
        {
            session::forget_key(self.host);
            self.sign_in()?;
            response = self.fetch_image(&image)?;
        }
        error::check_status(response.status, self.auth_kind())?;
        Ok(response.body)
    }

    fn fetch_image(&self, image: &Image) -> Result<NetResponse> {
        self.transmit(
            Method::Get,
            &self.image_url(image),
            IMAGE_ACCEPT,
            Vec::new(),
            None,
        )
    }

    // ---- plumbing ----------------------------------------------------------------------------

    /// Fetches every page of a list, or fails: a listing that is cut short or miscounted is
    /// unreadable, never a smaller list.
    fn complete(
        &self,
        mut fetch: impl FnMut(i32) -> Result<Paged<SeriesDto>>,
    ) -> Result<HashSet<i64>> {
        let mut ids = HashSet::new();
        for page in 1..=MAX_BULK_PAGES {
            let batch = fetch(i32::try_from(page).map_err(|_| error::unreadable_response())?)?;
            let pagination = batch.pagination.ok_or_else(error::unreadable_response)?;
            if pagination.has_next() && batch.items.is_empty() {
                return Err(error::unreadable_response());
            }
            ids.extend(batch.items.iter().map(|series| series.id));
            if !pagination.has_next() {
                return if usize::try_from(pagination.total_items).ok() == Some(ids.len()) {
                    Ok(ids)
                } else {
                    Err(error::unreadable_response())
                };
            }
        }
        Err(error::unreadable_response())
    }

    fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        parse(&self.execute(Method::Get, path, "application/json", None)?)
    }

    /// Like [`Client::get_json`] for an endpoint only administrators may call.
    fn admin_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let response = self.execute_response(Method::Get, path, "application/json", None)?;
        if response.status == 403 {
            return Err(error::admin_required());
        }
        error::check_status(response.status, self.auth_kind())?;
        parse(&response)
    }

    fn get_paged<T: DeserializeOwned>(&self, path: &str, requested: i32) -> Result<Paged<T>> {
        let response = self.execute(Method::Get, path, "application/json", None)?;
        paged(&response, requested)
    }

    fn post_paged<T: DeserializeOwned>(
        &self,
        path: &str,
        body: Option<&Value>,
        requested: i32,
    ) -> Result<Paged<T>> {
        let body = body
            .map(|body| serde_json::to_vec(body).map_err(error::unencodable_request))
            .transpose()?;
        let response = self.execute(Method::Post, path, "application/json", body)?;
        paged(&response, requested)
    }

    /// Sends a write and requires Kavita's acknowledgment.
    fn acknowledge(&self, path: &str, body: &Value) -> Result<()> {
        let body = serde_json::to_vec(body).map_err(error::unencodable_request)?;
        let response = self.execute_response(Method::Post, path, "application/json", Some(body))?;
        error::check_acknowledged(response.status, self.auth_kind())
    }

    fn execute(
        &self,
        method: Method,
        path: &str,
        accept: &str,
        body: Option<Vec<u8>>,
    ) -> Result<NetResponse> {
        let response = self.execute_response(method, path, accept, body)?;
        error::check_status(response.status, self.auth_kind())?;
        Ok(response)
    }

    /// Sends an authenticated request without interpreting its status, for endpoint-specific
    /// status handling. A 401 is answered once with a fresh key or a JWT.
    fn execute_response(
        &self,
        method: Method,
        path: &str,
        accept: &str,
        body: Option<Vec<u8>>,
    ) -> Result<NetResponse> {
        let url = format!("{}{path}", self.base);
        let mut response =
            self.transmit(method, &url, accept, self.auth_headers(), body.clone())?;
        if response.status == 401 && self.recover()? {
            response = self.transmit(method, &url, accept, self.auth_headers(), body)?;
        }
        Ok(response)
    }

    fn transmit(
        &self,
        method: Method,
        url: &str,
        accept: &str,
        mut headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
    ) -> Result<NetResponse> {
        headers.push(("Accept".to_owned(), accept.to_owned()));
        if body.is_some() {
            headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
        }
        let request = HttpRequest {
            method,
            url: url.to_owned(),
            headers,
            body,
        };
        self.host.send(&request).map_err(|_| error::unreachable())
    }
}

/// The most digits an id may have: Kavita's ids are 32-bit, so this is generous, and it keeps
/// every id well inside `i64`.
const MAX_ID_DIGITS: usize = 15;

/// Checks an opaque id Ito hands the plugin (a series, chapter, library or collection key) is
/// a plain positive number before a request is built from it or credentials are read.
pub fn parse_id(key: &str) -> Result<i64> {
    let valid =
        !key.is_empty() && key.len() <= MAX_ID_DIGITS && key.bytes().all(|b| b.is_ascii_digit());
    match key.parse::<i64>() {
        Ok(id) if valid && id > 0 => Ok(id),
        _ => Err(error::invalid_key()),
    }
}

fn parse<T: DeserializeOwned>(response: &NetResponse) -> Result<T> {
    serde_json::from_slice(&response.body).map_err(|_| error::unreadable_response())
}

fn paged<T: DeserializeOwned>(response: &NetResponse, requested: i32) -> Result<Paged<T>> {
    let items: Vec<T> = parse(response)?;
    let pagination = response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("pagination"))
        .and_then(|(_, value)| serde_json::from_str::<Pagination>(value).ok());
    let page = Paged {
        items,
        pagination,
        requested,
    };
    // A server that reports more pages than it returned a page for would repeat forever.
    if page.pagination.is_some_and(|p| p.has_next()) && page.items.is_empty() {
        return Err(error::unreadable_response());
    }
    Ok(page)
}
