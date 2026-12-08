//! Checked Suwayomi platform requests and ownership boundaries.

use ito_rs::site::{HttpPolicy, OriginUse, SiteDeclaration, UserOrigin};
use ito_rs::sync::{EntryRef, MediaKindWire};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{Failure, Result};
use crate::gql::Client;
use crate::host::Host;
use crate::keys::{ChapterId, MangaId, MediaKey};
use crate::queries::{Document, OpKind};
use crate::settings;

pub const NOT_ACKNOWLEDGED: &str = "Suwayomi did not acknowledge the requested change. Its remote outcome may be unknown; refresh before making another change.";

pub fn site() -> SiteDeclaration {
    SiteDeclaration {
        v: 1,
        user_origin: Some(UserOrigin {
            setting_id: settings::SERVER_URL.into(),
            label: Some("Suwayomi server".into()),
            http: HttpPolicy::PrivateNetworkOnly,
            uses: vec![
                OriginUse::Sync,
                OriginUse::Pages,
                OriginUse::Actions,
                OriginUse::Images,
                OriginUse::SignIn,
            ],
            account_setting_ids: vec![
                settings::AUTH_MODE.into(),
                settings::USERNAME.into(),
                settings::PASSWORD.into(),
            ],
            account_label_setting_id: Some(settings::USERNAME.into()),
        }),
        manifest_origin: None,
    }
}

pub fn query<H: Host>(
    client: &Client<'_, H>,
    text: &'static str,
    variables: Value,
) -> Result<Value> {
    request(client, OpKind::Query, text, variables)
}

pub fn mutate<H: Host>(client: &Client<'_, H>, text: &'static str, input: Value) -> Result<Value> {
    request(client, OpKind::Mutation, text, json!({"input": input}))
}

fn request<H: Host>(
    client: &Client<'_, H>,
    kind: OpKind,
    text: &'static str,
    variables: Value,
) -> Result<Value> {
    let operation = Document { kind, text }.with(variables);
    match kind {
        OpKind::Query => client.run(&operation),
        OpKind::Mutation => client.run_once(&operation),
    }
    .map_err(redact)
}

pub fn redact(error: Failure) -> Failure {
    match error {
        Failure::Reported(_) => Failure::NotApplied(
            "Suwayomi rejected the operation. Refresh the server state before trying another change.",
        ),
        other => other,
    }
}

pub fn decode<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|_| Failure::Unreadable)
}

/// Moves an owned response field into its DTO without cloning a connection's payload.
pub fn field<T: DeserializeOwned>(mut data: Value, name: &str) -> Result<T> {
    decode(data.get_mut(name).ok_or(Failure::Unreadable)?.take())
}

pub fn object<'a>(value: &'a Value, name: &str) -> Result<&'a Value> {
    value
        .get(name)
        .filter(|v| v.is_object())
        .ok_or(Failure::Unreadable)
}

pub fn array<'a>(value: &'a Value, name: &str) -> Result<&'a [Value]> {
    value
        .get(name)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or(Failure::Unreadable)
}

pub fn text<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value
        .get(name)
        .and_then(Value::as_str)
        .ok_or(Failure::Unreadable)
}

pub fn int(value: &Value, name: &str) -> Result<i32> {
    value
        .get(name)
        .and_then(Value::as_i64)
        .and_then(|n| i32::try_from(n).ok())
        .ok_or(Failure::Unreadable)
}

pub fn boolean(value: &Value, name: &str) -> Result<bool> {
    value
        .get(name)
        .and_then(Value::as_bool)
        .ok_or(Failure::Unreadable)
}

pub fn require(condition: bool) -> Result<()> {
    condition
        .then_some(())
        .ok_or(Failure::NotApplied(NOT_ACKNOWLEDGED))
}

pub fn decimal(value: &str) -> Result<i32> {
    Ok(ChapterId::parse(value)?.get())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MangaState {
    pub id: i32,
    pub source_id: String,
    pub url: String,
    pub title: String,
    pub status: String,
    pub in_library: bool,
    pub in_library_at: String,
    pub categories: Connection<Category>,
}

#[derive(Debug, Deserialize)]
pub struct Category {
    pub id: i32,
    pub name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Connection<T> {
    pub total_count: usize,
    pub page_info: PageInfo,
    pub nodes: Vec<T>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageInfo {
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChapterState {
    pub id: i32,
    pub manga_id: i32,
    pub chapter_number: Option<f64>,
    pub is_read: bool,
    pub is_bookmarked: bool,
    pub is_downloaded: bool,
    pub last_page_read: i32,
    pub page_count: i32,
    pub last_read_at: String,
}

pub const MANGA_STATE: &str = "query PlatformManga($id:Int!){manga(id:$id){id sourceId url title status inLibrary inLibraryAt categories{totalCount pageInfo{hasNextPage endCursor} nodes{id name}}}}";
pub const LIBRARY_STATE: &str = "query PlatformLibrary($first:Int!,$after:Cursor){mangas(filter:{inLibrary:{equalTo:true}},order:[{by:ID}],first:$first,after:$after){totalCount pageInfo{hasNextPage endCursor} nodes{id sourceId url title status inLibrary inLibraryAt categories{totalCount pageInfo{hasNextPage endCursor} nodes{id name}}}}}";
pub const CHAPTER_STATE: &str = "query PlatformChapter($id:Int!){chapter(id:$id){id mangaId chapterNumber isRead isBookmarked isDownloaded lastPageRead pageCount lastReadAt manga{id sourceId url}}}";
pub const CHAPTER_STATES: &str = "query PlatformChapters($id:Int!,$first:Int!,$after:Cursor){chapters(condition:{mangaId:$id},order:[{by:ID}],first:$first,after:$after){totalCount pageInfo{hasNextPage endCursor} nodes{id mangaId chapterNumber isRead isBookmarked isDownloaded lastPageRead pageCount lastReadAt}}}";
pub const UPDATE_CHAPTER: &str = "mutation PlatformUpdateChapter($input:UpdateChapterInput!){updateChapter(input:$input){chapter{id mangaId chapterNumber isRead isBookmarked isDownloaded lastPageRead pageCount lastReadAt}}}";
pub const UPDATE_MEMBERSHIP: &str = "mutation PlatformMembership($input:UpdateMangaInput!){updateManga(input:$input){manga{id inLibrary}}}";
pub const UPDATE_CATEGORIES: &str = "mutation PlatformCategories($input:UpdateMangaCategoriesInput!){updateMangaCategories(input:$input){manga{id categories{totalCount pageInfo{hasNextPage endCursor} nodes{id name}}}}}";

pub fn manga<H: Host>(client: &Client<'_, H>, entry: &EntryRef) -> Result<MangaState> {
    require(entry.kind == MediaKindWire::Manga)?;
    let key = MediaKey::parse(&entry.key)?;
    let data = query(client, MANGA_STATE, json!({"id":key.manga().get()}))?;
    let state: MangaState = field(data, "manga")?;
    require(state.id == key.manga().get())?;
    key.verify(&state.source_id, &state.url)?;
    complete(&state.categories)?;
    Ok(state)
}

pub fn chapter<H: Host>(
    client: &Client<'_, H>,
    entry: &EntryRef,
    key: &str,
) -> Result<ChapterState> {
    require(entry.kind == MediaKindWire::Manga)?;
    let media = MediaKey::parse(&entry.key)?;
    let id = ChapterId::parse(key)?.get();
    let data = query(client, CHAPTER_STATE, json!({"id":id}))?;
    let value = object(&data, "chapter")?;
    let state: ChapterState = decode(value.clone())?;
    require(state.id == id && state.manga_id == media.manga().get())?;
    let owner = object(value, "manga")?;
    require(int(owner, "id")? == media.manga().get())?;
    media.verify(text(owner, "sourceId")?, text(owner, "url")?)?;
    Ok(state)
}

pub fn complete<T>(connection: &Connection<T>) -> Result<()> {
    require(!connection.page_info.has_next_page && connection.nodes.len() == connection.total_count)
}

pub fn entry(state: &MangaState) -> EntryRef {
    EntryRef {
        kind: MediaKindWire::Manga,
        key: crate::keys::media_key(MangaId::new(state.id), &state.source_id, &state.url),
    }
}

pub fn milliseconds(seconds: &str) -> Result<Option<i64>> {
    let n: i64 = seconds.parse().map_err(|_| Failure::Unreadable)?;
    if n == 0 {
        return Ok(None);
    }
    require(n > 0)?;
    n.checked_mul(1000).map(Some).ok_or(Failure::Unreadable)
}

/// Transfers are same-server and within the configured base path; never turn an API URL into navigation.
pub fn transfer_url<H: Host>(client: &Client<'_, H>, path: &str) -> Result<String> {
    let base = client.base();
    let origin = client.config().server.origin();
    let url = if path.starts_with('/') && !path.starts_with("//") {
        format!("{origin}{path}")
    } else {
        path.to_owned()
    };
    require(
        url.strip_prefix(&base)
            .is_some_and(|suffix| suffix.starts_with('/')),
    )?;
    let suffix = url.strip_prefix(&base).ok_or(Failure::InvalidLink)?;
    let path_only = suffix.split('?').next().ok_or(Failure::InvalidLink)?;
    let lower = path_only.to_ascii_lowercase();
    require(
        !url.contains(['#', '\\', '\r', '\n'])
            && !lower.contains('%')
            && !path_only.split('/').any(|s| s == "." || s == ".."),
    )?;
    require(path_only.starts_with("/api/graphql/files/backup/"))?;
    Ok(url)
}
