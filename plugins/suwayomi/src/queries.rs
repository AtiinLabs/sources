//! The GraphQL documents the plugin sends.
//!
//! Every mutation takes its `input` as a variable, and only the fields the plugin reads are
//! selected: an unknown field fails a whole document on an older server, and the fields that
//! are resolved per title on the server (`unreadCount`, `categories`, …) are never selected in
//! lists.

use serde_json::{Value, json};

/// Whether a document reads or changes server state. Only reads are retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Query,
    Mutation,
}

/// A GraphQL document.
#[derive(Debug, Clone, Copy)]
pub struct Document {
    pub kind: OpKind,
    pub text: &'static str,
}

impl Document {
    const fn query(text: &'static str) -> Self {
        Self {
            kind: OpKind::Query,
            text,
        }
    }

    const fn mutation(text: &'static str) -> Self {
        Self {
            kind: OpKind::Mutation,
            text,
        }
    }

    /// The document with its variables.
    pub fn with(self, variables: Value) -> Operation {
        Operation {
            document: self,
            variables,
        }
    }
}

/// A document and the variables to run it with.
#[derive(Debug, Clone)]
pub struct Operation {
    pub document: Document,
    pub variables: Value,
}

impl Operation {
    /// The request body: `{"query", "variables"}`.
    pub fn body(&self) -> Value {
        json!({ "query": self.document.text, "variables": self.variables })
    }
}

/// Public in every sign-in mode.
pub const PROBE: Document = Document::query("query Probe { aboutServer { name version } }");

/// Answers only with valid credentials, and names the server's sign-in mode.
pub const AUTH_CHECK: Document = Document::query("query AuthCheck { settings { authMode } }");

pub const LOGIN: Document = Document::mutation(
    "mutation Login($input: LoginInput!) { login(input:$input) { accessToken refreshToken } }",
);

pub const REFRESH_TOKEN: Document = Document::mutation(
    "mutation RefreshToken($input: RefreshTokenInput!) { refreshToken(input:$input) { accessToken } }",
);

pub const SOURCES_ALL: Document = Document::query(
    "query SourcesAll { sources(order:[{by:NAME}], first:2000) { nodes { id lang displayName contentWarning supportsLatest extension { name } } } }",
);

pub const SOURCES_BY_LANGUAGE: Document = Document::query(
    "query SourcesByLanguage($langs: [String!]) { sources(filter:{lang:{in:$langs}}, order:[{by:NAME}], first:2000) { nodes { id lang displayName contentWarning supportsLatest extension { name } } } }",
);

pub const SOURCES_BY_ID: Document = Document::query(
    "query SourcesById($ids: [LongString!]!) { sources(filter:{id:{in:$ids}}, order:[{by:NAME}], first:2000) { nodes { id lang displayName contentWarning supportsLatest extension { name } } } }",
);

pub const CATEGORIES: Document =
    Document::query("query Categories { categories(order:[{by:ORDER}]) { nodes { id name } } }");

/// One page of the library, by offset, which is stateless.
pub const LIBRARY: Document = Document::query(
    "query Library($filter: MangaFilterInput, $order: [MangaOrderInput!], $first: Int!, $offset: Int!) { mangas(filter:$filter, order:$order, first:$first, offset:$offset) { totalCount nodes { id sourceId url title thumbnailUrl thumbnailUrlLastFetched source { contentWarning } } } }",
);

pub const HISTORY: Document = Document::query(
    "query History($first: Int!, $offset: Int!) { chapters(filter:{lastReadAt:{greaterThan:\"0\"}}, order:[{by:LAST_READ_AT, byType:DESC}], first:$first, offset:$offset) { totalCount nodes { id manga { id sourceId url title thumbnailUrl thumbnailUrlLastFetched source { contentWarning } } } } }",
);

pub const UPDATES: Document = Document::query(
    "query Updates($first: Int!, $offset: Int!) { chapters(filter:{inLibrary:{equalTo:true}, isRead:{equalTo:false}}, order:[{by:FETCHED_AT, byType:DESC},{by:SOURCE_ORDER, byType:DESC}], first:$first, offset:$offset) { totalCount nodes { id name chapterNumber uploadDate fetchedAt manga { id sourceId url title thumbnailUrl thumbnailUrlLastFetched source { contentWarning } } } } }",
);

/// Browse, latest and search of one source. A mutation, because the server stores what it
/// returns.
pub const BROWSE: Document = Document::mutation(
    "mutation Browse($input: FetchSourceMangaInput!) { fetchSourceManga(input:$input) { hasNextPage mangas { id sourceId url title thumbnailUrl thumbnailUrlLastFetched source { contentWarning } } } }",
);

/// The filter lists of several sources, three levels of groups deep. Asking for sources by id
/// instead of one source makes a source that is gone simply absent.
pub const SOURCE_FILTERS: Document = Document::query(
    "query SourceFilters($ids: [LongString!]!) { sources(filter:{id:{in:$ids}}) { nodes { id filters { __typename ... on CheckBoxFilter { name default } ... on HeaderFilter { name } ... on SeparatorFilter { name } ... on SelectFilter { name selectDefault: default values } ... on SortFilter { name sortDefault: default { index ascending } sortValues: values } ... on TextFilter { name textDefault: default } ... on TriStateFilter { name triDefault: default } ... on GroupFilter { name filters { __typename ... on CheckBoxFilter { name default } ... on TriStateFilter { name triDefault: default } ... on TextFilter { name textDefault: default } ... on SelectFilter { name selectDefault: default values } ... on SortFilter { name sortDefault: default { index ascending } sortValues: values } ... on HeaderFilter { name } ... on SeparatorFilter { name } ... on GroupFilter { name filters { __typename ... on CheckBoxFilter { name default } ... on TriStateFilter { name triDefault: default } ... on TextFilter { name textDefault: default } ... on SelectFilter { name selectDefault: default values } ... on SortFilter { name sortDefault: default { index ascending } sortValues: values } } } } } } } } }",
);

pub const MANGA_DETAIL: Document = Document::query(
    "query MangaDetail($id: Int!) { manga(id:$id) { id sourceId url realUrl title thumbnailUrl thumbnailUrlLastFetched initialized author artist description genre status chaptersLastFetchedAt chaptersAge source { contentWarning } } }",
);

/// Asks the source for the title's details and chapters. The chapters are read back from the
/// database with [`CHAPTERS`], which is paged and bounded.
pub const REFRESH_MANGA: Document = Document::mutation(
    "mutation RefreshManga($input: FetchMangaAndChaptersInput!) { fetchMangaAndChapters(input:$input) { manga { id initialized chaptersLastFetchedAt } } }",
);

pub const CHAPTERS: Document = Document::query(
    "query Chapters($mangaId: Int!, $first: Int!, $offset: Int!) { chapters(condition:{mangaId:$mangaId}, order:[{by:SOURCE_ORDER, byType:DESC}], first:$first, offset:$offset) { totalCount nodes { id name chapterNumber scanlator uploadDate sourceOrder url } } }",
);

/// The server only serves a chapter's pages after this has run once.
pub const PAGES: Document = Document::mutation(
    "mutation Pages($input: FetchChapterPagesInput!) { fetchChapterPages(input:$input) { pages } }",
);

pub const CHAPTER_OWNER: Document = Document::query(
    "query ChapterOwner($id: Int!) { chapter(id:$id) { id mangaId isRead manga { id sourceId url } } }",
);

pub const MARK_READ: Document = Document::mutation(
    "mutation MarkRead($input: UpdateChapterInput!) { updateChapter(input:$input) { chapter { id isRead } } }",
);

pub const SUGGESTIONS: Document = Document::query(
    "query Suggest($q: String!) { mangas(filter:{inLibrary:{equalTo:true}, title:{includesInsensitive:$q}}, first:8) { nodes { title } } }",
);

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE_FIELDS: &str =
        "id lang displayName contentWarning supportsLatest extension { name }";

    #[test]
    fn source_fields_are_selected_the_same_way_everywhere() {
        for document in [SOURCES_ALL, SOURCES_BY_LANGUAGE, SOURCES_BY_ID] {
            assert!(document.text.contains(SOURCE_FIELDS), "{}", document.text);
        }
    }

    #[test]
    fn a_body_carries_the_document_and_its_variables() {
        let body = MANGA_DETAIL.with(json!({"id": 7})).body();
        assert_eq!(body["variables"]["id"], 7);
        assert!(
            body["query"]
                .as_str()
                .unwrap()
                .starts_with("query MangaDetail")
        );
    }

    #[test]
    fn only_reads_are_queries() {
        for document in [
            PROBE, AUTH_CHECK, CATEGORIES, LIBRARY, HISTORY, UPDATES, CHAPTERS,
        ] {
            assert_eq!(document.kind, OpKind::Query, "{}", document.text);
        }
        for document in [LOGIN, BROWSE, REFRESH_MANGA, PAGES, MARK_READ] {
            assert_eq!(document.kind, OpKind::Mutation, "{}", document.text);
        }
    }

    #[test]
    fn every_document_is_balanced() {
        let documents = [
            PROBE,
            AUTH_CHECK,
            LOGIN,
            REFRESH_TOKEN,
            SOURCES_ALL,
            SOURCES_BY_LANGUAGE,
            SOURCES_BY_ID,
            CATEGORIES,
            LIBRARY,
            HISTORY,
            UPDATES,
            BROWSE,
            SOURCE_FILTERS,
            MANGA_DETAIL,
            REFRESH_MANGA,
            CHAPTERS,
            PAGES,
            CHAPTER_OWNER,
            MARK_READ,
            SUGGESTIONS,
        ];
        for document in documents {
            for (open, close) in [('{', '}'), ('(', ')'), ('[', ']')] {
                let opened = document.text.matches(open).count();
                let closed = document.text.matches(close).count();
                assert_eq!(opened, closed, "{open}{close} in {}", document.text);
            }
        }
    }
}
