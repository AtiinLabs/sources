//! Opt-in integration against an explicitly disposable loopback Komga, never a real server.
//!
//! Run with a server that only holds throwaway books and an administrator account. Set
//! `ITO_KOMGA_DISPOSABLE_URL` to its loopback address and either
//! `ITO_KOMGA_DISPOSABLE_API_KEY`, or `ITO_KOMGA_DISPOSABLE_USER` and
//! `ITO_KOMGA_DISPOSABLE_PASSWORD`, then run:
//!
//! ```sh
//! cargo test --locked live_tests:: -- --ignored --test-threads=1
//! ```
//!
//! The tests mark books read and unread, start library jobs, and create and delete their own
//! collections and users (each removed again, even when an assertion fails). They refuse any
//! address that is not a loopback one.

use std::collections::BTreeMap;
use std::io::Write;
use std::process::{Command, Stdio};

use ito_rs::actions::{ActionOutcome, ActionRequest, ActionTarget};
use ito_rs::net::NetResponse;
use ito_rs::pages::PageRequest;
use ito_rs::sync::{
    ChapterRef, EntryRef, EventOutcome, MediaKindWire, PullScope, ReadOrigin, RemoteChapterState,
    SyncEvent, SyncEventEnvelope, SyncPullRequest, SyncPushRequest, SyncTopic,
};

use crate::api::{Client, SeriesQuery};
use crate::host::{Host, HttpRequest, Method};
use crate::testing::FakeHost;
use crate::{actions, management, service, sync};

struct LiveHost {
    settings: FakeHost,
}

impl Host for LiveHost {
    fn get_setting(&self, key: &str) -> ito_rs::Result<Option<String>> {
        self.settings.get_setting(key)
    }

    fn send(&self, request: &HttpRequest) -> ito_rs::Result<NetResponse> {
        let failed = || ito_rs::Error::Net("disposable transport failed".into());
        let mut command = Command::new("curl");
        command.args([
            "--silent",
            "--show-error",
            "--include",
            "--max-time",
            "20",
            "--request",
            match request.method {
                Method::Get => "GET",
                Method::Post => "POST",
                Method::Patch => "PATCH",
                Method::Delete => "DELETE",
            },
            &request.url,
        ]);
        for (key, value) in &request.headers {
            command.args(["--header", &format!("{key}: {value}")]);
        }
        if request.body.is_some() {
            command.args(["--data-binary", "@-"]);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| failed())?;
        let mut stdin = child.stdin.take().ok_or_else(failed)?;
        if let Some(body) = &request.body {
            stdin.write_all(body).map_err(|_| failed())?;
        }
        drop(stdin);
        let output = child.wait_with_output().map_err(|_| failed())?;
        if !output.status.success() {
            return Err(failed());
        }
        let separator = output
            .stdout
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .ok_or_else(failed)?;
        let head = std::str::from_utf8(&output.stdout[..separator]).map_err(|_| failed())?;
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .ok_or_else(failed)?;
        Ok(NetResponse {
            status,
            headers: Default::default(),
            body: output.stdout[separator + 4..].to_vec(),
        })
    }

    fn parse_epub_document(
        &self,
        _xhtml: &[u8],
        _book_id: &str,
        _spine_path: &str,
    ) -> ito_rs::Result<Vec<ito_rs::models::Page>> {
        unreachable!("the disposable library holds no EPUBs")
    }
}

fn disposable_url() -> String {
    let url = std::env::var("ITO_KOMGA_DISPOSABLE_URL")
        .unwrap_or_else(|_| panic!("ITO_KOMGA_DISPOSABLE_URL is required"));
    assert!(
        url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:"),
        "the live test only runs against a loopback server"
    );
    url
}

/// The administrator the environment names: an API key when given, else a username and password.
fn live_host() -> LiveHost {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is required"));
    let settings = FakeHost::new().setting("server_url", &disposable_url());
    let settings = match std::env::var("ITO_KOMGA_DISPOSABLE_API_KEY") {
        Ok(key) => settings.setting("api_key", &key),
        Err(_) => settings
            .setting("username", &var("ITO_KOMGA_DISPOSABLE_USER"))
            .setting("password", &var("ITO_KOMGA_DISPOSABLE_PASSWORD")),
    };
    LiveHost { settings }
}

/// Another account on the same disposable server, by its username and password.
fn account_host(username: &str, password: &str) -> LiveHost {
    LiveHost {
        settings: FakeHost::new()
            .setting("server_url", &disposable_url())
            .setting("username", username)
            .setting("password", password),
    }
}

fn entry(key: &str) -> EntryRef {
    EntryRef {
        kind: MediaKindWire::Manga,
        key: key.into(),
    }
}

fn push(host: &LiveHost, series: &str, events: Vec<SyncEvent>) -> Vec<EventOutcome> {
    let request = SyncPushRequest {
        v: 1,
        now_ms: 1,
        entry: entry(series),
        events: events
            .into_iter()
            .enumerate()
            .map(|(id, event)| SyncEventEnvelope {
                id: id as u64,
                event,
            })
            .collect(),
    };
    sync::push(host, &request)
        .expect("push")
        .results
        .into_iter()
        .map(|result| {
            assert!(
                result.code.is_none(),
                "unexpected failure {:?}",
                result.code
            );
            result.outcome
        })
        .collect()
}

fn chapter(key: &str) -> ChapterRef {
    ChapterRef {
        key: key.into(),
        number: None,
    }
}

fn read(key: &str, read: bool) -> SyncEvent {
    SyncEvent::ChapterRead {
        chapter: chapter(key),
        read,
        at_ms: 1,
        origin: ReadOrigin::Manual,
    }
}

fn page(key: &str, index: u32, count: u32) -> SyncEvent {
    SyncEvent::PageProgress {
        chapter: chapter(key),
        page: index,
        page_count: Some(count),
        at_ms: 1,
    }
}

fn pull_entry(host: &LiveHost, series: &str) -> Vec<RemoteChapterState> {
    let request = SyncPullRequest {
        v: 1,
        now_ms: 1,
        scope: PullScope::Entry,
        entry: Some(entry(series)),
        topics: vec![SyncTopic::ReadState, SyncTopic::PageProgress],
        cursor: None,
        limit: 200,
        watermark: None,
    };
    let mut response = sync::pull(host, &request).expect("entry pull");
    let state = response.entries.remove(0);
    assert!(state.chapters_complete);
    state.chapters
}

fn row_action(id: &str, library: &str, confirmed: bool) -> ActionRequest {
    ActionRequest {
        v: 1,
        now_ms: 1,
        target: ActionTarget::Row {
            page_id: "libraries".into(),
            row_id: library.into(),
            params: BTreeMap::new(),
        },
        action_id: id.into(),
        inputs: BTreeMap::new(),
        confirmed,
        invocation_id: None,
        continuation: None,
    }
}

#[test]
#[ignore = "needs a disposable Komga; see the module documentation"]
fn progress_syncs_both_ways_and_libraries_scan_against_a_real_server() {
    let host = live_host();
    assert!(
        service::test_connection(&host)
            .unwrap()
            .starts_with("Connected to Komga")
    );

    // The Libraries page lists real libraries and a scan is queued, not finished.
    let page_request = PageRequest {
        v: 1,
        now_ms: 1,
        page_id: "libraries".into(),
        params: BTreeMap::new(),
        cursor: None,
        query: None,
        filters: BTreeMap::new(),
        limit: 50,
    };
    let libraries = management::page(&host, &page_request).unwrap();
    let library = libraries.sections[0].rows[0].id.clone();
    for (id, confirmed) in [(actions::SCAN, false), (actions::SCAN_DEEP, true)] {
        let result = actions::run(&host, row_action(id, &library, confirmed)).unwrap();
        assert_eq!(result.outcome, ActionOutcome::Started);
    }

    // A series with at least three books holds the whole scenario.
    let client = Client::connect(&host).unwrap();
    let series = client.series_page(SeriesQuery::All, 1).unwrap().content;
    let (series_id, books) = series
        .iter()
        .find_map(|series| {
            let books = client.series_books_complete(&series.id).ok()?;
            (books.len() >= 3).then(|| (series.id.clone(), books))
        })
        .expect("a series with three books");
    let [first, second, third] = [&books[0].id, &books[1].id, &books[2].id];
    let pages = u32::try_from(books[0].media.pages_count).unwrap();
    assert!(pages >= 3, "the books need at least three pages");

    // Start from unread. A replay of the same unread is already applied.
    let unread: Vec<SyncEvent> = [first, second, third].map(|id| read(id, false)).into();
    push(&host, &series_id, unread.clone());
    assert!(
        push(&host, &series_id, unread)
            .iter()
            .all(|outcome| *outcome == EventOutcome::AlreadyApplied)
    );
    assert!(
        pull_entry(&host, &series_id)
            .iter()
            .all(|c| c.read == Some(false) && c.last_page.is_none())
    );

    // Page progress: Ito index 1 is Komga page 2; it never goes back.
    assert_eq!(
        push(&host, &series_id, vec![page(first, 1, pages)]),
        [EventOutcome::Ok]
    );
    assert_eq!(
        push(&host, &series_id, vec![page(first, 1, pages)]),
        [EventOutcome::AlreadyApplied]
    );
    assert_eq!(
        push(&host, &series_id, vec![page(first, 0, pages)]),
        [EventOutcome::AlreadyApplied]
    );
    let chapters = pull_entry(&host, &series_id);
    assert_eq!(chapters[0].last_page, Some(1));
    assert_eq!(chapters[0].read, Some(false));

    // Completion, then unread, through the same two endpoints Komga documents.
    assert_eq!(
        push(&host, &series_id, vec![read(second, true)]),
        [EventOutcome::Ok]
    );
    assert_eq!(
        push(&host, &series_id, vec![page(second, 0, pages)]),
        [EventOutcome::AlreadyApplied]
    );
    let chapters = pull_entry(&host, &series_id);
    assert_eq!(chapters[1].read, Some(true));
    assert!(chapters[1].read_at_ms.is_some());
    assert_eq!(chapters[1].last_page, Some(pages - 1));
    assert_eq!(
        push(&host, &series_id, vec![read(second, false)]),
        [EventOutcome::Ok]
    );
    assert_eq!(pull_entry(&host, &series_id)[1].read, Some(false));

    // Reaching the last page completes the book, as in Komga's own readers.
    assert_eq!(
        push(&host, &series_id, vec![page(third, pages - 1, pages)]),
        [EventOutcome::Ok]
    );
    assert_eq!(pull_entry(&host, &series_id)[2].read, Some(true));

    // A library pull finds the series by its progress and reports the same state.
    let request = SyncPullRequest {
        v: 1,
        now_ms: 1,
        scope: PullScope::Library,
        entry: None,
        topics: vec![SyncTopic::ReadState, SyncTopic::PageProgress],
        cursor: None,
        limit: 200,
        watermark: None,
    };
    let mut cursor = None;
    let mut found = false;
    loop {
        let mut request = request.clone();
        request.cursor = cursor;
        let response = sync::pull(&host, &request).unwrap();
        found |= response
            .entries
            .iter()
            .any(|entry| entry.entry.key == series_id);
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert!(found);

    // Leave the server as it was found.
    push(
        &host,
        &series_id,
        [first, second, third].map(|id| read(id, false)).into(),
    );
}

// ---- accounts, pages, jobs and collections ----------------------------------------------------

use ito_rs::sync::{EventCategory, SyncEventResult};
use serde_json::{Value, json};

use crate::error::Failure;
use crate::settings::Settings;

/// A request made straight to the server, for setup and checks the plugin has no call for.
fn raw(host: &LiveHost, method: Method, path: &str, body: Option<Value>) -> NetResponse {
    let settings = Settings::load(host).expect("settings");
    let (name, value) = settings.auth.header();
    let mut headers = vec![
        (name.to_owned(), value),
        ("Accept".to_owned(), "application/json".to_owned()),
    ];
    if body.is_some() {
        headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
    }
    host.send(&HttpRequest {
        method,
        url: format!("{}{path}", settings.server_url),
        headers,
        body: body.map(|body| serde_json::to_vec(&body).unwrap()),
    })
    .expect("the disposable server answers")
}

fn raw_json(response: &NetResponse) -> Value {
    serde_json::from_slice(&response.body).expect("JSON")
}

/// Deletes what a test created, when it ends or panics.
struct Cleanup<'a> {
    host: &'a LiveHost,
    steps: Vec<(Method, String, Option<Value>)>,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        for (method, path, body) in self.steps.drain(..).rev() {
            raw(self.host, method, &path, body);
        }
    }
}

fn series_ids(host: &LiveHost, count: usize) -> Vec<String> {
    let ids: Vec<String> = Client::connect(host)
        .unwrap()
        .series_page(SeriesQuery::All, 1)
        .unwrap()
        .content
        .into_iter()
        .map(|series| series.id)
        .collect();
    assert!(
        ids.len() >= count,
        "the disposable server needs {count} series"
    );
    ids
}

fn create_collection(
    host: &LiveHost,
    cleanup: &mut Cleanup<'_>,
    name: &str,
    members: &[&str],
) -> String {
    let response = raw(
        host,
        Method::Post,
        "/api/v1/collections",
        Some(json!({ "name": name, "ordered": false, "seriesIds": members })),
    );
    assert_eq!(response.status, 200);
    let id = raw_json(&response)["id"].as_str().unwrap().to_owned();
    cleanup
        .steps
        .push((Method::Delete, format!("/api/v1/collections/{id}"), None));
    id
}

fn create_user(
    host: &LiveHost,
    cleanup: &mut Cleanup<'_>,
    email: &str,
    password: &str,
    roles: &[&str],
) -> String {
    // An earlier run that was killed may have left the user behind.
    let users = raw_json(&raw(host, Method::Get, "/api/v2/users", None));
    for user in users.as_array().unwrap() {
        if user["email"] == email {
            let id = user["id"].as_str().unwrap();
            raw(host, Method::Delete, &format!("/api/v2/users/{id}"), None);
        }
    }
    let response = raw(
        host,
        Method::Post,
        "/api/v2/users",
        Some(json!({ "email": email, "password": password, "roles": roles })),
    );
    assert_eq!(response.status, 201);
    let id = raw_json(&response)["id"].as_str().unwrap().to_owned();
    cleanup
        .steps
        .push((Method::Delete, format!("/api/v2/users/{id}"), None));
    id
}

fn categories_changed(desired: &[&str], managed: &[&str]) -> SyncEvent {
    SyncEvent::CategoriesChanged {
        categories: desired
            .iter()
            .map(|id| EventCategory {
                ito_name: "Live category".into(),
                remote_id: Some((*id).to_owned()),
            })
            .collect(),
        managed_remote_ids: Some(managed.iter().map(|id| (*id).to_owned()).collect()),
    }
}

fn push_raw(host: &LiveHost, series: &str, event: SyncEvent) -> SyncEventResult {
    let request = SyncPushRequest {
        v: 1,
        now_ms: 1,
        entry: entry(series),
        events: vec![SyncEventEnvelope { id: 1, event }],
    };
    sync::push(host, &request).expect("push").results.remove(0)
}

fn members(host: &LiveHost, collection: &str) -> Vec<String> {
    Client::connect(host)
        .unwrap()
        .collection(collection)
        .unwrap()
        .series_ids
}

fn page_request(page_id: &str) -> PageRequest {
    PageRequest {
        v: 1,
        now_ms: 1,
        page_id: page_id.into(),
        params: BTreeMap::new(),
        cursor: None,
        query: None,
        filters: BTreeMap::new(),
        limit: 50,
    }
}

fn action(id: &str, target: ActionTarget, confirmed: bool) -> ActionRequest {
    ActionRequest {
        v: 1,
        now_ms: 1,
        target,
        action_id: id.into(),
        inputs: BTreeMap::new(),
        confirmed,
        invocation_id: None,
        continuation: None,
    }
}

#[test]
#[ignore = "needs a disposable Komga; see the module documentation"]
fn account_pages_and_server_jobs_against_a_real_server() {
    use ito_rs::pages::Navigation;

    let host = live_host();
    let text = service::test_connection(&host).unwrap();
    assert!(text.contains("This account is an administrator."), "{text}");

    // The pages read real data. The account page never carries an API key's value.
    let account = management::page(&host, &page_request("account")).unwrap();
    let shown = serde_json::to_string(&account).unwrap();
    if let Ok(key) = std::env::var("ITO_KOMGA_DISPOSABLE_API_KEY") {
        assert!(!shown.contains(&key), "the account page showed an API key");
    }
    assert!(shown.contains("Administrator"));
    assert!(
        account
            .sections
            .iter()
            .flat_map(|s| &s.rows)
            .any(|row| matches!(row.navigation, Some(Navigation::ServerLink { .. })))
    );
    let server = management::page(&host, &page_request("server")).unwrap();
    assert!(
        server.sections[0]
            .rows
            .iter()
            .any(|row| row.id == "version")
    );
    assert!(server.actions.iter().all(|action| action.enabled));
    for page in ["collections", "readlists", "libraries"] {
        management::page(&host, &page_request(page)).unwrap();
    }
    let libraries = management::page(&host, &page_request("libraries")).unwrap();
    let library = libraries.sections[0].rows[0].clone();
    assert!(library.actions.iter().all(|action| action.enabled));

    // Every library, series and book job is queued (202), never reported as finished.
    for id in [
        actions::SCAN,
        actions::LIBRARY_ANALYZE,
        actions::LIBRARY_REFRESH_METADATA,
    ] {
        let result = actions::run(&host, row_action(id, &library.id, false)).unwrap();
        assert_eq!(result.outcome, ActionOutcome::Started, "{id}");
    }
    for id in [actions::SCAN_DEEP, actions::EMPTY_TRASH] {
        let result = actions::run(&host, row_action(id, &library.id, true)).unwrap();
        assert_eq!(result.outcome, ActionOutcome::Started, "{id}");
    }
    let series = series_ids(&host, 1).remove(0);
    let book = Client::connect(&host)
        .unwrap()
        .series_books_complete(&series)
        .unwrap()
        .remove(0)
        .id;
    for id in [actions::SERIES_ANALYZE, actions::SERIES_REFRESH_METADATA] {
        let target = ActionTarget::Entry {
            entry: entry(&series),
        };
        let result = actions::run(&host, action(id, target, false)).unwrap();
        assert_eq!(result.outcome, ActionOutcome::Started, "{id}");
    }
    for id in [actions::BOOK_ANALYZE, actions::BOOK_REFRESH_METADATA] {
        let target = ActionTarget::Chapter {
            entry: entry(&series),
            chapter: chapter(&book),
        };
        let result = actions::run(&host, action(id, target, false)).unwrap();
        assert_eq!(result.outcome, ActionOutcome::Started, "{id}");
    }
    // A job for a series that is not there is an error, though Komga answers 202 for it.
    let missing = ActionTarget::Entry {
        entry: entry("NOSUCHSERIES"),
    };
    assert!(actions::run(&host, action(actions::SERIES_ANALYZE, missing, false)).is_err());

    // Clearing the queue reports a count or an empty queue, never "started".
    let result = actions::run(
        &host,
        action(actions::CLEAR_QUEUE, ActionTarget::Source, true),
    )
    .unwrap();
    assert!(matches!(
        result.outcome,
        ActionOutcome::Done | ActionOutcome::NoChange
    ));

    // Series read state, both ways, then left unread as it was found.
    let client = Client::connect(&host).unwrap();
    let target = || ActionTarget::Entry {
        entry: entry(&series),
    };
    let result = actions::run(&host, action(actions::SERIES_MARK_READ, target(), false)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::Done);
    let after = client.series(&series).unwrap();
    assert_eq!(
        (after.books_unread_count, after.books_in_progress_count),
        (0, 0)
    );
    assert_eq!(
        actions::run(&host, action(actions::SERIES_MARK_READ, target(), false))
            .unwrap()
            .outcome,
        ActionOutcome::NoChange
    );
    let result = actions::run(&host, action(actions::SERIES_MARK_UNREAD, target(), true)).unwrap();
    assert_eq!(result.outcome, ActionOutcome::Done);
    assert_eq!(client.series(&series).unwrap().books_read_count, 0);
    assert_eq!(
        actions::run(&host, action(actions::SERIES_MARK_UNREAD, target(), true))
            .unwrap()
            .outcome,
        ActionOutcome::NoChange
    );

    // The stub a pull carries holds the series' real title and cover.
    let request = SyncPullRequest {
        v: 1,
        now_ms: 1,
        scope: PullScope::Entry,
        entry: Some(entry(&series)),
        topics: vec![SyncTopic::ReadState],
        cursor: None,
        limit: 200,
        watermark: None,
    };
    let state = sync::pull(&host, &request).unwrap().entries.remove(0);
    let stub = state.stub.expect("a stub");
    assert!(!stub.title.is_empty() && stub.cover.is_some());
}

#[test]
#[ignore = "needs a disposable Komga; see the module documentation"]
fn collections_replace_their_members_and_sync_as_categories_against_a_real_server() {
    let host = live_host();
    let client = Client::connect(&host).unwrap();
    let ids = series_ids(&host, 3);
    let [first, second, third] = [&ids[0], &ids[1], &ids[2]];
    let mut cleanup = Cleanup {
        host: &host,
        steps: Vec::new(),
    };
    let collection = create_collection(&host, &mut cleanup, "Ito live categories", &[first]);

    // What the server does with a PATCH, which category sync relies on: it replaces the whole
    // member list (not a merge), refuses an empty list and a repeated series, and a refused
    // change leaves the collection as it was.
    client
        .set_collection_series(&collection, std::slice::from_ref(second))
        .unwrap();
    assert_eq!(members(&host, &collection), std::slice::from_ref(second));
    client
        .set_collection_series(&collection, &[first.clone(), third.clone()])
        .unwrap();
    assert_eq!(members(&host, &collection), [first.clone(), third.clone()]);
    for refused in [vec![], vec![first.clone(), first.clone()]] {
        let failure = client
            .set_collection_series(&collection, &refused)
            .unwrap_err();
        assert!(matches!(
            failure,
            Failure::Refused {
                code: "collection.rejected",
                ..
            }
        ));
        assert_eq!(members(&host, &collection), [first.clone(), third.clone()]);
    }
    client
        .set_collection_series(&collection, std::slice::from_ref(first))
        .unwrap();

    // The collection is a remote category by Komga's own id.
    assert!(
        sync::categories(&client)
            .unwrap()
            .iter()
            .any(|category| category.id == collection && category.name == "Ito live categories")
    );

    // An entry pull reports membership; the second series is not a member yet.
    let pull = |series: &str, scope: PullScope| {
        let request = SyncPullRequest {
            v: 1,
            now_ms: 1,
            scope,
            entry: Some(entry(series)),
            topics: vec![SyncTopic::Categories],
            cursor: None,
            limit: 200,
            watermark: None,
        };
        sync::pull(&host, &request).unwrap().entries.remove(0)
    };
    // Other collections on the server may hold these series too; only this one is asserted.
    let in_collection = |ids: Option<Vec<String>>| ids.is_some_and(|ids| ids.contains(&collection));
    assert!(in_collection(pull(first, PullScope::Entry).category_ids));
    assert!(!in_collection(pull(second, PullScope::Entry).category_ids));

    // Adding, replaying, removing; the replay is already applied.
    let add = || {
        push_raw(
            &host,
            second,
            categories_changed(&[&collection], &[&collection]),
        )
    };
    assert_eq!(add().outcome, EventOutcome::Ok);
    assert_eq!(members(&host, &collection), [first.clone(), second.clone()]);
    assert_eq!(add().outcome, EventOutcome::AlreadyApplied);
    assert!(in_collection(pull(second, PullScope::Entry).category_ids));
    let remove = push_raw(&host, second, categories_changed(&[], &[&collection]));
    assert_eq!(remove.outcome, EventOutcome::Ok);
    assert_eq!(members(&host, &collection), std::slice::from_ref(first));

    // Not managed: untouched. The last member: refused, and nothing changes.
    let unmanaged = push_raw(&host, first, categories_changed(&[], &[]));
    assert_eq!(unmanaged.outcome, EventOutcome::AlreadyApplied);
    let last = push_raw(&host, first, categories_changed(&[], &[&collection]));
    assert_eq!(last.code.as_deref(), Some("collection.would_be_empty"));
    assert_eq!(members(&host, &collection), std::slice::from_ref(first));
    let unknown = push_raw(
        &host,
        first,
        categories_changed(&["NOSUCHCOLLECTION"], &["NOSUCHCOLLECTION"]),
    );
    assert_eq!(unknown.code.as_deref(), Some("category.unknown"));

    // A library pull finds the series with its collection.
    let mut cursor = None;
    let mut found = false;
    loop {
        let request = SyncPullRequest {
            v: 1,
            now_ms: 1,
            scope: PullScope::Library,
            entry: None,
            topics: vec![SyncTopic::Categories],
            cursor,
            limit: 200,
            watermark: None,
        };
        let response = sync::pull(&host, &request).unwrap();
        found |= response.entries.iter().any(|state| {
            state.entry.key == *first
                && state
                    .category_ids
                    .as_ref()
                    .is_some_and(|ids| ids.contains(&collection))
        });
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert!(found);
}

#[test]
#[ignore = "needs a disposable Komga; see the module documentation"]
fn a_standard_account_is_told_what_it_cannot_do_against_a_real_server() {
    let admin = live_host();
    let ids = series_ids(&admin, 2);
    let mut cleanup = Cleanup {
        host: &admin,
        steps: Vec::new(),
    };
    let collection = create_collection(&admin, &mut cleanup, "Ito live standard", &[&ids[0]]);
    let email = "ito-live-standard@example.test";
    let password = "Standard-Live-Pass-1!";
    create_user(&admin, &mut cleanup, email, password, &["USER"]);
    let user = account_host(email, password);

    let text = service::test_connection(&user).unwrap();
    assert!(text.contains("not an administrator"), "{text}");

    // Server jobs are offered disabled, with the reason; the user's own read state is not.
    let library = management::page(&user, &page_request("libraries"))
        .unwrap()
        .sections[0]
        .rows[0]
        .clone();
    assert!(
        library
            .actions
            .iter()
            .all(|action| !action.enabled && action.disabled_reason.is_some())
    );
    let entry_actions = actions::list(
        &user,
        &ActionTarget::Entry {
            entry: entry(&ids[0]),
        },
    )
    .unwrap();
    let enabled: Vec<&str> = entry_actions
        .iter()
        .filter(|a| a.enabled)
        .map(|a| a.id.as_str())
        .collect();
    assert_eq!(
        enabled,
        [actions::SERIES_MARK_READ, actions::SERIES_MARK_UNREAD]
    );

    // Komga's own 403 is reported as the administrator requirement, as Unauthorized.
    let denied = actions::run(&user, row_action(actions::SCAN, &library.id, false)).unwrap_err();
    assert!(matches!(&denied, Failure::Rejected(text) if text.contains("administrator")));
    let denied = actions::run(
        &user,
        action(actions::CLEAR_QUEUE, ActionTarget::Source, true),
    )
    .unwrap_err();
    assert!(matches!(&denied, Failure::Rejected(text) if text.contains("administrator")));

    // The server page says what it needs, and category sync refuses before writing.
    let server = management::page(&user, &page_request("server")).unwrap();
    assert!(server.empty.is_some());
    let result = push_raw(
        &user,
        &ids[1],
        categories_changed(&[&collection], &[&collection]),
    );
    assert_eq!(result.code.as_deref(), Some("account.not_admin"));
    assert_eq!(members(&admin, &collection), [ids[0].clone()]);

    // The user's own read state still works, and is put back.
    let target = || ActionTarget::Entry {
        entry: entry(&ids[0]),
    };
    assert_eq!(
        actions::run(&user, action(actions::SERIES_MARK_READ, target(), false))
            .unwrap()
            .outcome,
        ActionOutcome::Done
    );
    assert_eq!(
        actions::run(&user, action(actions::SERIES_MARK_UNREAD, target(), true))
            .unwrap()
            .outcome,
        ActionOutcome::Done
    );
}

#[test]
#[ignore = "needs a disposable Komga; see the module documentation"]
fn a_collection_an_administrator_only_partly_sees_is_never_rewritten_against_a_real_server() {
    let admin = live_host();
    let ids = series_ids(&admin, 3);
    let [visible, hidden, other] = [&ids[0], &ids[1], &ids[2]];
    let mut cleanup = Cleanup {
        host: &admin,
        steps: Vec::new(),
    };
    // One series carries a sharing label that the restricted administrator may not see.
    let label = raw(
        &admin,
        Method::Patch,
        &format!("/api/v1/series/{hidden}/metadata"),
        Some(json!({ "sharingLabels": ["ito-live-hidden"] })),
    );
    assert_eq!(label.status, 204);
    cleanup.steps.push((
        Method::Patch,
        format!("/api/v1/series/{hidden}/metadata"),
        Some(json!({ "sharingLabels": [] })),
    ));
    let collection = create_collection(
        &admin,
        &mut cleanup,
        "Ito live partly hidden",
        &[visible, hidden],
    );
    let email = "ito-live-restricted@example.test";
    let password = "Restricted-Live-Pass-1!";
    let user_id = create_user(&admin, &mut cleanup, email, password, &["ADMIN", "USER"]);
    let response = raw(
        &admin,
        Method::Patch,
        &format!("/api/v2/users/{user_id}"),
        Some(json!({ "labelsExclude": ["ito-live-hidden"] })),
    );
    assert_eq!(response.status, 204);
    let restricted = account_host(email, password);

    // The restricted administrator sees the collection `filtered`, with only the visible series.
    let seen = Client::connect(&restricted)
        .unwrap()
        .collection(&collection)
        .unwrap();
    assert!(seen.filtered);
    assert_eq!(seen.series_ids, std::slice::from_ref(visible));

    // Adding to it, or removing from it, would send that partial list, so it is refused and the
    // hidden series stays a member.
    for (series, event) in [
        (other, categories_changed(&[&collection], &[&collection])),
        (visible, categories_changed(&[], &[&collection])),
    ] {
        let result = push_raw(&restricted, series, event);
        assert_eq!(result.code.as_deref(), Some("collection.partly_hidden"));
        assert_eq!(
            members(&admin, &collection),
            [visible.clone(), hidden.clone()]
        );
    }
}
