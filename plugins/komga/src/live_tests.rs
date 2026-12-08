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
//! The test marks books read and unread and starts a library scan. It refuses any address that
//! is not a loopback one.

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

fn live_host() -> LiveHost {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is required"));
    let url = var("ITO_KOMGA_DISPOSABLE_URL");
    assert!(
        url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:"),
        "the live test only runs against a loopback server"
    );
    let settings = FakeHost::new().setting("server_url", &url);
    // An API key, when given, is the credential; otherwise the account's username and password.
    let settings = match std::env::var("ITO_KOMGA_DISPOSABLE_API_KEY") {
        Ok(key) => settings.setting("api_key", &key),
        Err(_) => settings
            .setting("username", &var("ITO_KOMGA_DISPOSABLE_USER"))
            .setting("password", &var("ITO_KOMGA_DISPOSABLE_PASSWORD")),
    };
    LiveHost { settings }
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
            .starts_with("Connected to Komga.")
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
