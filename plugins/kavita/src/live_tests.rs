//! Opt-in integration against an explicitly disposable loopback Kavita, never a real server.
//!
//! Run with a server that only holds throwaway books, an administrator and a standard user.
//! Set `ITO_KAVITA_DISPOSABLE_URL` to its loopback address, `ITO_KAVITA_DISPOSABLE_ADMIN_KEY`
//! to the administrator's auth key, and `ITO_KAVITA_DISPOSABLE_READER_KEY`,
//! `ITO_KAVITA_DISPOSABLE_READER_USER` and `ITO_KAVITA_DISPOSABLE_READER_PASSWORD` to the
//! standard user's key and sign-in, then run:
//!
//! ```sh
//! cargo test --locked live_tests:: -- --ignored --test-threads=1
//! ```
//!
//! The server needs the libraries the unit-test fixtures describe: Manga (Alpha, Beta and Delta
//! Series), Comics (Gamma Series, Pdf Sample) and Books (Harbor Notes, two EPUBs). The tests
//! change the standard user's progress, Want to Read list and one collection of their own,
//! each put back afterwards even when an assertion fails, and start library jobs as the
//! administrator. They refuse any address that is not a loopback one.

use std::io::Write;
use std::process::{Command, Stdio};

use ito_rs::actions::{ActionOutcome, ActionRequest, ActionTarget};
use ito_rs::models::{ContentKind, Listing, PageContent};
use ito_rs::net::NetResponse;
use ito_rs::pages::PageRequest;
use ito_rs::sync::{
    ChapterRef, EntryRef, EventCategory, EventOutcome, MediaKindWire, PullScope, ReadOrigin,
    SyncEvent, SyncEventEnvelope, SyncPullRequest, SyncPushRequest, SyncTopic,
};

use crate::api::Client;
use crate::host::{Host, HttpRequest, Method, TextMode};
use crate::testing::FakeHost;
use crate::{actions, management, service, sync};

struct LiveHost {
    settings: FakeHost,
}

impl Host for LiveHost {
    fn get_setting(&self, key: &str) -> ito_rs::Result<Option<String>> {
        self.settings.get_setting(key)
    }

    fn store_secret(&self, key: &str, value: &str) {
        self.settings.store_secret(key, value);
    }

    fn forget_secret(&self, key: &str) {
        self.settings.forget_secret(key);
    }

    fn send(&self, request: &HttpRequest) -> ito_rs::Result<NetResponse> {
        let failed = || ito_rs::Error::Net("disposable transport failed".into());
        let mut command = Command::new("curl");
        command.args([
            "--silent",
            "--show-error",
            "--include",
            "--max-time",
            "30",
            "--request",
            match request.method {
                Method::Get => "GET",
                Method::Post => "POST",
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
        let headers = head
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
            .collect();
        Ok(NetResponse {
            status,
            headers,
            body: output.stdout[separator + 4..].to_vec(),
        })
    }

    fn decode_entities(&self, text: &str, mode: TextMode) -> ito_rs::Result<String> {
        self.settings.decode_entities(text, mode)
    }
}

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is required"))
}

fn disposable_url() -> String {
    let url = var("ITO_KAVITA_DISPOSABLE_URL");
    assert!(
        url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:"),
        "the live test only runs against a loopback server"
    );
    url
}

fn with_key(key_var: &str) -> LiveHost {
    LiveHost {
        settings: FakeHost::new()
            .setting("server_url", &disposable_url())
            .setting("api_key", &var(key_var)),
    }
}

fn admin() -> LiveHost {
    with_key("ITO_KAVITA_DISPOSABLE_ADMIN_KEY")
}

fn reader() -> LiveHost {
    with_key("ITO_KAVITA_DISPOSABLE_READER_KEY")
}

fn reader_by_password() -> LiveHost {
    LiveHost {
        settings: FakeHost::new()
            .setting("server_url", &disposable_url())
            .setting("username", &var("ITO_KAVITA_DISPOSABLE_READER_USER"))
            .setting("password", &var("ITO_KAVITA_DISPOSABLE_READER_PASSWORD")),
    }
}

/// An arbitrary request to the disposable server as an account, for setup and cleanup the
/// plugin itself never does (creating and deleting a collection).
fn raw(host: &LiveHost, method: Method, path: &str, body: Option<&str>) -> NetResponse {
    let key = host
        .settings
        .get_setting("api_key")
        .unwrap()
        .expect("an API key account");
    host.send(&HttpRequest {
        method,
        url: format!("{}{path}", disposable_url()),
        headers: vec![
            ("x-api-key".to_owned(), key),
            ("Content-Type".to_owned(), "application/json".to_owned()),
        ],
        body: body.map(|body| body.as_bytes().to_vec()),
    })
    .expect("a response")
}

fn manga_entry(key: &str) -> EntryRef {
    EntryRef {
        kind: MediaKindWire::Manga,
        key: key.to_owned(),
    }
}

fn series_id(host: &LiveHost, name: &str) -> String {
    service::search(host, name, 1)
        .unwrap()
        .entries
        .into_iter()
        .find(|manga| manga.title == name)
        .unwrap_or_else(|| panic!("the disposable server has no series named {name}"))
        .key
}

fn push_one(host: &LiveHost, series: &str, event: SyncEvent) -> EventOutcome {
    let request = SyncPushRequest {
        v: 1,
        now_ms: 0,
        entry: manga_entry(series),
        events: vec![SyncEventEnvelope { id: 1, event }],
    };
    let response = sync::push(host, &request).expect("a push response");
    let result = &response.results[0];
    assert!(
        result.outcome != EventOutcome::Error,
        "push failed: {:?} {:?}",
        result.category,
        result.code
    );
    result.outcome.clone()
}

fn pull_entry(host: &LiveHost, series: &str) -> ito_rs::sync::RemoteEntryState {
    let request = SyncPullRequest {
        v: 1,
        now_ms: 0,
        scope: PullScope::Entry,
        entry: Some(manga_entry(series)),
        topics: vec![
            SyncTopic::Library,
            SyncTopic::Categories,
            SyncTopic::ReadState,
            SyncTopic::PageProgress,
        ],
        cursor: None,
        limit: 20,
        watermark: None,
    };
    sync::pull(host, &request)
        .expect("a pull response")
        .entries
        .remove(0)
}

fn chapters_of(host: &LiveHost, series: &str) -> Vec<ito_rs::models::manga::Chapter> {
    let mut manga = service::search(host, "", 1).unwrap().entries.remove(0);
    manga.key = series.to_owned();
    service::manga_update(host, manga, false, true)
        .unwrap()
        .chapters
        .unwrap()
}

fn action(
    host: &LiveHost,
    target: ActionTarget,
    id: &str,
    confirmed: bool,
) -> ito_rs::Result<ito_rs::actions::ActionResult> {
    actions::run(
        host,
        ActionRequest {
            v: 1,
            now_ms: 0,
            target,
            action_id: id.to_owned(),
            inputs: Default::default(),
            confirmed,
            invocation_id: None,
            continuation: None,
        },
    )
    .map_err(Into::into)
}

fn page_of(
    host: &LiveHost,
    page_id: &str,
    params: &[(&str, &str)],
) -> ito_rs::pages::ManagementPage {
    management::page(
        host,
        &PageRequest {
            v: 1,
            now_ms: 0,
            page_id: page_id.to_owned(),
            params: params
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            cursor: None,
            query: None,
            filters: Default::default(),
            limit: 100,
        },
    )
    .unwrap_or_else(|error| panic!("page {page_id} failed: {}", ito_rs::Error::from(error)))
}

/// Puts a series back the way the test found it, however the test ends.
struct Restore<'a>(Box<dyn Fn() + 'a>);

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        (self.0)();
    }
}

// ---- connection and auth ----------------------------------------------------------------------

#[test]
#[ignore = "needs the disposable Kavita server"]
fn test_connection_names_each_account_and_never_a_secret() {
    let text = service::test_connection(&admin()).unwrap();
    assert!(
        text.contains("as admin") && text.contains("is an administrator"),
        "{text}"
    );
    let text = service::test_connection(&reader()).unwrap();
    assert!(
        text.contains("as reader") && text.contains("not an administrator"),
        "{text}"
    );
    let by_password = reader_by_password();
    let text = service::test_connection(&by_password).unwrap();
    assert!(text.contains("as reader"), "{text}");
    for secret in [
        "ITO_KAVITA_DISPOSABLE_READER_PASSWORD",
        "ITO_KAVITA_DISPOSABLE_READER_KEY",
    ] {
        assert!(!text.contains(&var(secret)), "{text}");
    }
}

#[test]
#[ignore = "needs the disposable Kavita server"]
fn a_sign_in_is_traded_for_a_key_that_is_remembered_and_reused() {
    let host = reader_by_password();
    service::manga_list(
        &host,
        &Listing {
            id: "all".into(),
            name: String::new(),
            kind: 0,
        },
        1,
    )
    .unwrap();
    let remembered = host.settings.secret("session").expect("a remembered key");
    assert!(!remembered.contains(&var("ITO_KAVITA_DISPOSABLE_READER_PASSWORD")));
    // The next operation signs in no more: the key it remembered is accepted.
    service::search(&host, "alpha", 1).unwrap();
    assert_eq!(
        host.settings.secret("session").as_deref(),
        Some(remembered.as_str())
    );
}

#[test]
#[ignore = "needs the disposable Kavita server"]
fn a_stale_remembered_key_is_replaced_and_a_wrong_password_is_rejected() {
    let host = reader_by_password();
    service::search(&host, "alpha", 1).unwrap();
    let good = host.settings.secret("session").unwrap();
    let stale = good.replacen(
        &serde_json::from_str::<serde_json::Value>(&good).unwrap()["key"]
            .as_str()
            .unwrap()
            .to_owned(),
        "stale-key-that-kavita-does-not-know",
        1,
    );
    host.store_secret("session", &stale);
    service::search(&host, "alpha", 1).unwrap();
    assert_eq!(
        host.settings.secret("session").as_deref(),
        Some(good.as_str())
    );

    // The key belongs to the server and username, not the password, so the remembered key
    // still opens the library; Test connection signs in with the password given and says no,
    // and with the key gone so does every other request.
    host.settings.set_setting("password", "definitely wrong");
    let error = service::test_connection(&host).unwrap_err();
    assert!(error.to_string().contains("rejected"), "{error}");
    assert_eq!(host.settings.secret("session"), None);
    let error = service::search(&host, "alpha", 1).unwrap_err();
    assert!(error.to_string().contains("rejected"), "{error}");
}

#[test]
#[ignore = "needs the disposable Kavita server"]
fn a_wrong_key_is_rejected_after_the_exchange_fallback_too() {
    let host = LiveHost {
        settings: FakeHost::new()
            .setting("server_url", &disposable_url())
            .setting("api_key", "definitely-not-a-key"),
    };
    let error = service::search(&host, "alpha", 1).unwrap_err();
    assert!(matches!(error, ito_rs::Error::Unauthorized(_)), "{error}");
}

// ---- browsing ---------------------------------------------------------------------------------

#[test]
#[ignore = "needs the disposable Kavita server"]
fn browsing_maps_series_chapters_pages_and_covers() {
    let host = reader();
    let layout = service::home(&host).unwrap();
    let titles: Vec<_> = layout
        .components
        .iter()
        .filter_map(|c| c.title.clone())
        .collect();
    for expected in ["On deck", "Recently added", "Want to read", "All series"] {
        assert!(
            titles.iter().any(|t| t == expected),
            "{expected} in {titles:?}"
        );
    }

    let delta = series_id(&host, "Delta Series");
    let chapters = chapters_of(&host, &delta);
    // Loose chapters, a volume's chapters and a special, each once.
    let numbered: Vec<_> = chapters.iter().filter_map(|c| c.chapter).collect();
    assert_eq!(numbered, [11.0, 10.0, 2.5, 2.0, 1.0]);
    assert!(chapters.last().unwrap().chapter.is_none());

    let alpha = series_id(&host, "Alpha Series");
    let chapter = chapters_of(&host, &alpha).pop().unwrap();
    let manga = {
        let mut stub = service::search(&host, "alpha", 1)
            .unwrap()
            .entries
            .remove(0);
        stub.key = alpha.clone();
        service::manga_update(&host, stub, true, false).unwrap()
    };
    assert_eq!(manga.title, "Alpha Series");
    let pages = service::page_list(&host, &chapter).unwrap();
    assert_eq!(pages.len(), 5);
    let PageContent::Url(first) = &pages[0].content else {
        panic!("an image page");
    };
    let path = first.strip_prefix("ito://com.atiinlabs.kavita/").unwrap();
    let bytes = service::image(&host, path).unwrap();
    assert!(bytes.starts_with(b"\x89PNG"), "a page is a PNG");
    let cover = manga.cover.unwrap();
    let cover = service::image(
        &host,
        cover.strip_prefix("ito://com.atiinlabs.kavita/").unwrap(),
    )
    .unwrap();
    assert!(cover.starts_with(b"\x89PNG"));
    let request = service::image_request(&host, path).unwrap();
    assert!(request.url.contains("apiKey="));
    assert!(!first.contains("apiKey"));
}

#[test]
#[ignore = "needs the disposable Kavita server"]
fn pdf_pages_are_rendered_images_and_epub_chapters_are_text() {
    let host = reader();
    let pdf = series_id(&host, "Pdf Sample");
    let chapter = chapters_of(&host, &pdf).pop().unwrap();
    assert_eq!(chapter.kind, ContentKind::Images);
    let pages = service::page_list(&host, &chapter).unwrap();
    assert_eq!(pages.len(), 2);
    let PageContent::Url(url) = &pages[1].content else {
        panic!("an image page");
    };
    let bytes = service::image(
        &host,
        url.strip_prefix("ito://com.atiinlabs.kavita/").unwrap(),
    )
    .unwrap();
    assert!(
        bytes.starts_with(b"\x89PNG"),
        "Kavita renders PDF pages to PNG"
    );

    let harbor = series_id(&host, "Harbor Notes");
    let chapters = chapters_of(&host, &harbor);
    assert!(chapters.iter().all(|c| c.kind == ContentKind::Text));
    let storm = chapters.first().unwrap();
    let text = service::page_list(&host, storm).unwrap();
    assert!(text.len() >= 3);
    let images: Vec<_> = text
        .iter()
        .filter_map(|page| match &page.content {
            PageContent::Url(url) => Some(url.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(images.len(), 1, "the lighthouse picture");
    let bytes = service::image(
        &host,
        images[0]
            .strip_prefix("ito://com.atiinlabs.kavita/")
            .unwrap(),
    )
    .unwrap();
    assert!(bytes.starts_with(b"\x89PNG"));
}

// ---- sync -------------------------------------------------------------------------------------

#[test]
#[ignore = "needs the disposable Kavita server"]
fn read_state_and_page_progress_round_trip() {
    let host = reader();
    let gamma = series_id(&host, "Gamma Series");
    let chapter = chapters_of(&host, &gamma).pop().unwrap();
    let key = chapter.key.clone();
    let reference = ChapterRef {
        key: key.clone(),
        number: chapter.chapter,
    };
    let _restore = Restore(Box::new(|| {
        let _ = push_one_quiet(&reader(), &gamma, &key);
    }));

    let progress = |page: u32| SyncEvent::PageProgress {
        chapter: reference.clone(),
        page,
        page_count: Some(5),
        at_ms: 0,
    };
    assert_eq!(push_one(&host, &gamma, progress(2)), EventOutcome::Ok);
    let state = pull_entry(&host, &gamma);
    let remote = state.chapters.iter().find(|c| c.key == key).unwrap();
    assert_eq!(
        (remote.last_page, remote.read, remote.page_count),
        (Some(2), Some(false), Some(5))
    );
    // Never lowers, never repeats.
    assert_eq!(
        push_one(&host, &gamma, progress(1)),
        EventOutcome::AlreadyApplied
    );
    assert_eq!(
        push_one(&host, &gamma, progress(2)),
        EventOutcome::AlreadyApplied
    );
    assert_eq!(push_one(&host, &gamma, progress(4)), EventOutcome::Ok);

    let read = SyncEvent::ChapterRead {
        chapter: reference.clone(),
        read: true,
        at_ms: 0,
        origin: ReadOrigin::Manual,
    };
    assert_eq!(push_one(&host, &gamma, read.clone()), EventOutcome::Ok);
    assert_eq!(push_one(&host, &gamma, read), EventOutcome::AlreadyApplied);
    let state = pull_entry(&host, &gamma);
    let remote = state.chapters.iter().find(|c| c.key == key).unwrap();
    assert_eq!((remote.read, remote.last_page), (Some(true), Some(4)));
    assert!(remote.read_at_ms.is_some());
    // A finished chapter takes no further page progress.
    assert_eq!(
        push_one(&host, &gamma, progress(1)),
        EventOutcome::AlreadyApplied
    );

    let unread = |origin| SyncEvent::ChapterRead {
        chapter: reference.clone(),
        read: false,
        at_ms: 0,
        origin,
    };
    assert_eq!(
        push_one(&host, &gamma, unread(ReadOrigin::MarkPrevious)),
        EventOutcome::Unsupported
    );
    assert_eq!(
        push_one(&host, &gamma, unread(ReadOrigin::Manual)),
        EventOutcome::Ok
    );
    let state = pull_entry(&host, &gamma);
    let remote = state.chapters.iter().find(|c| c.key == key).unwrap();
    assert_eq!((remote.read, remote.last_page), (Some(false), None));

    // A chapter of another series is refused, and nothing is written.
    let other = series_id(&host, "Alpha Series");
    let request = SyncPushRequest {
        v: 1,
        now_ms: 0,
        entry: manga_entry(&other),
        events: vec![SyncEventEnvelope {
            id: 1,
            event: progress(1),
        }],
    };
    let response = sync::push(&host, &request).unwrap();
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("chapter.not_in_entry")
    );
}

/// Resets a chapter to unread, ignoring any failure: cleanup only.
fn push_one_quiet(host: &LiveHost, series: &str, chapter: &str) -> Option<()> {
    let request = SyncPushRequest {
        v: 1,
        now_ms: 0,
        entry: manga_entry(series),
        events: vec![SyncEventEnvelope {
            id: 1,
            event: SyncEvent::ChapterRead {
                chapter: ChapterRef {
                    key: chapter.to_owned(),
                    number: None,
                },
                read: false,
                at_ms: 0,
                origin: ReadOrigin::Manual,
            },
        }],
    };
    sync::push(host, &request).ok().map(|_| ())
}

#[test]
#[ignore = "needs the disposable Kavita server"]
fn the_library_is_the_want_to_read_list() {
    let host = reader();
    let harbor = series_id(&host, "Harbor Notes");
    let _restore = Restore(Box::new(|| {
        let _ = push_one_event(&reader(), &harbor, SyncEvent::LibraryRemoved { at_ms: 0 });
    }));
    assert_eq!(pull_entry(&host, &harbor).in_library, Some(false));
    assert_eq!(
        push_one(&host, &harbor, SyncEvent::LibraryAdded { at_ms: 0 }),
        EventOutcome::Ok
    );
    assert_eq!(
        push_one(&host, &harbor, SyncEvent::LibraryAdded { at_ms: 0 }),
        EventOutcome::AlreadyApplied
    );
    assert_eq!(pull_entry(&host, &harbor).in_library, Some(true));

    // The library pull agrees with the entry pull for every series.
    let request = SyncPullRequest {
        v: 1,
        now_ms: 0,
        scope: PullScope::Library,
        entry: None,
        topics: vec![SyncTopic::Library],
        cursor: None,
        limit: 100,
        watermark: None,
    };
    let response = sync::pull(&host, &request).unwrap();
    let wanted: Vec<_> = response
        .entries
        .iter()
        .filter(|state| state.in_library == Some(true))
        .map(|state| state.entry.key.clone())
        .collect();
    assert!(wanted.contains(&harbor));

    assert_eq!(
        push_one(&host, &harbor, SyncEvent::LibraryRemoved { at_ms: 0 }),
        EventOutcome::Ok
    );
    assert_eq!(pull_entry(&host, &harbor).in_library, Some(false));
}

fn push_one_event(host: &LiveHost, series: &str, event: SyncEvent) -> Option<()> {
    let request = SyncPushRequest {
        v: 1,
        now_ms: 0,
        entry: manga_entry(series),
        events: vec![SyncEventEnvelope { id: 1, event }],
    };
    sync::push(host, &request).ok().map(|_| ())
}

#[test]
#[ignore = "needs the disposable Kavita server"]
fn categories_are_the_users_own_collections_and_changes_are_scoped() {
    let host = reader();
    let alpha = series_id(&host, "Alpha Series");
    let gamma = series_id(&host, "Gamma Series");
    let created = raw(
        &host,
        Method::Post,
        "/api/Collection/update-for-series",
        Some(&format!(
            r#"{{"collectionTagId":0,"collectionTagTitle":"Ito Live Test","seriesIds":[{alpha}]}}"#
        )),
    );
    assert_eq!(created.status, 200);
    let client = Client::connect(&host).unwrap();
    let ours = sync::categories(&client)
        .unwrap()
        .into_iter()
        .find(|category| category.name == "Ito Live Test")
        .expect("the collection is a category");
    let id = ours.id.clone();
    let _restore = Restore(Box::new(|| {
        let _ = raw(
            &reader(),
            Method::Delete,
            &format!("/api/Collection?tagId={id}"),
            None,
        );
    }));
    let desired = |ids: &[&str]| SyncEvent::CategoriesChanged {
        categories: ids
            .iter()
            .map(|id| EventCategory {
                ito_name: "x".to_owned(),
                remote_id: Some((*id).to_owned()),
            })
            .collect(),
        managed_remote_ids: Some(vec![ours.id.clone()]),
    };
    assert_eq!(
        push_one(&host, &gamma, desired(&[&ours.id])),
        EventOutcome::Ok
    );
    assert_eq!(
        pull_entry(&host, &gamma).category_ids,
        Some(vec![ours.id.clone()])
    );
    assert_eq!(
        push_one(&host, &gamma, desired(&[&ours.id])),
        EventOutcome::AlreadyApplied
    );
    // The members that were there stay: Kavita merges.
    assert!(
        pull_entry(&host, &alpha)
            .category_ids
            .unwrap()
            .contains(&ours.id)
    );

    assert_eq!(push_one(&host, &gamma, desired(&[])), EventOutcome::Ok);
    assert_eq!(pull_entry(&host, &gamma).category_ids, Some(Vec::new()));

    // Alpha is the collection's last series, and Kavita would delete the collection.
    let request = SyncPushRequest {
        v: 1,
        now_ms: 0,
        entry: manga_entry(&alpha),
        events: vec![SyncEventEnvelope {
            id: 1,
            event: desired(&[]),
        }],
    };
    let response = sync::push(&host, &request).unwrap();
    assert_eq!(
        response.results[0].code.as_deref(),
        Some("collection.would_be_empty")
    );
    assert!(
        sync::categories(&client)
            .unwrap()
            .iter()
            .any(|c| c.id == ours.id)
    );
}

// ---- actions ----------------------------------------------------------------------------------

#[test]
#[ignore = "needs the disposable Kavita server"]
fn jobs_are_started_for_administrators_and_refused_for_everyone_else() {
    let host = admin();
    let library = page_of(&host, "libraries", &[]);
    let row = library.sections[0].rows[0].id.clone();
    let target = ActionTarget::Row {
        page_id: "libraries".to_owned(),
        row_id: row.clone(),
        params: Default::default(),
    };
    let result = action(&host, target.clone(), "library.scan", false).unwrap();
    assert_eq!(result.outcome, ActionOutcome::Started);
    let missing = ActionTarget::Row {
        page_id: "libraries".to_owned(),
        row_id: "9999".to_owned(),
        params: Default::default(),
    };
    assert!(action(&host, missing, "library.scan", false).is_err());

    let delta = series_id(&host, "Delta Series");
    let series = ActionTarget::Entry {
        entry: manga_entry(&delta),
    };
    for id in ["series.scan", "series.refresh_metadata", "series.analyze"] {
        assert_eq!(
            action(&host, series.clone(), id, false).unwrap().outcome,
            ActionOutcome::Started,
            "{id}"
        );
    }
    let result = action(&host, ActionTarget::Source, "server.backup", false).unwrap();
    assert_eq!(result.outcome, ActionOutcome::Started);

    let reader = reader();
    let error = action(&reader, target, "library.scan", false).unwrap_err();
    assert!(error.to_string().contains("administrator"), "{error}");
    let error = action(&reader, ActionTarget::Source, "server.backup", false).unwrap_err();
    assert!(error.to_string().contains("administrator"), "{error}");
}

#[test]
#[ignore = "needs the disposable Kavita server"]
fn series_read_state_and_want_to_read_actions_change_and_restore_the_users_own_state() {
    let host = reader();
    let pdf = series_id(&host, "Pdf Sample");
    let target = ActionTarget::Entry {
        entry: manga_entry(&pdf),
    };
    let _restore = Restore(Box::new(|| {
        let r = reader();
        let t = ActionTarget::Entry {
            entry: manga_entry(&series_id(&r, "Pdf Sample")),
        };
        let _ = action(&r, t.clone(), "series.mark_unread", true);
        let _ = action(&r, t, "series.unwant", false);
    }));

    assert_eq!(
        action(&host, target.clone(), "series.mark_read", false)
            .unwrap()
            .outcome,
        ActionOutcome::Done
    );
    assert_eq!(
        action(&host, target.clone(), "series.mark_read", false)
            .unwrap()
            .outcome,
        ActionOutcome::NoChange
    );
    assert_eq!(
        action(&host, target.clone(), "series.mark_unread", true)
            .unwrap()
            .outcome,
        ActionOutcome::Done
    );
    assert_eq!(
        action(&host, target.clone(), "series.mark_unread", true)
            .unwrap()
            .outcome,
        ActionOutcome::NoChange
    );
    assert_eq!(
        action(&host, target.clone(), "series.want", false)
            .unwrap()
            .outcome,
        ActionOutcome::Done
    );
    assert_eq!(
        action(&host, target.clone(), "series.want", false)
            .unwrap()
            .outcome,
        ActionOutcome::NoChange
    );
    assert_eq!(
        action(&host, target, "series.unwant", false)
            .unwrap()
            .outcome,
        ActionOutcome::Done
    );
}

// ---- management -------------------------------------------------------------------------------

#[test]
#[ignore = "needs the disposable Kavita server"]
fn every_management_page_renders_and_none_holds_a_key() {
    for host in [admin(), reader()] {
        let key = host.settings.get_setting("api_key").unwrap().unwrap();
        for (id, params) in [
            ("libraries", vec![]),
            ("collections", vec![]),
            ("reading_lists", vec![]),
            ("want_to_read", vec![]),
            ("account", vec![]),
            ("server", vec![]),
        ] {
            let page = page_of(&host, id, &params);
            let text = serde_json::to_string(&page).unwrap();
            assert!(!text.contains(&key), "{id} shows a key");
        }
    }
    let libraries = page_of(&admin(), "libraries", &[]);
    assert_eq!(libraries.sections[0].rows.len(), 3);
    let server = page_of(&admin(), "server", &[]);
    assert!(server.sections.iter().any(|s| s.id == "jobs"));
    assert!(page_of(&reader(), "server", &[]).empty.is_some());

    // A collection and a reading list open into their members.
    let collections = page_of(&reader(), "collections", &[]);
    if let Some(row) = collections.sections[0].rows.first() {
        let page = page_of(&reader(), "collection", &[("id", &row.id)]);
        assert!(!page.title.is_empty());
    }
    let lists = page_of(&reader(), "reading_lists", &[]);
    if let Some(row) = lists.sections[0].rows.first() {
        let page = page_of(&reader(), "reading_list", &[("id", &row.id)]);
        assert!(!page.sections[0].rows.is_empty());
    }
}

#[test]
#[ignore = "needs the disposable Kavita server"]
fn the_jwt_exchange_older_servers_need_answers_with_a_token_that_authenticates() {
    use crate::dto::LoginDto;
    let host = reader();
    let key = var("ITO_KAVITA_DISPOSABLE_READER_KEY");
    let exchange = host
        .send(&HttpRequest {
            method: Method::Post,
            url: format!(
                "{}/api/Plugin/authenticate?apiKey={key}&pluginName=Ito",
                disposable_url()
            ),
            headers: Vec::new(),
            body: None,
        })
        .unwrap();
    assert_eq!(exchange.status, 200);
    let login: LoginDto = serde_json::from_slice(&exchange.body).unwrap();
    assert!(!login.token.is_empty());
    let account = host
        .send(&HttpRequest {
            method: Method::Get,
            url: format!("{}/api/Account", disposable_url()),
            headers: vec![(
                "Authorization".to_owned(),
                format!("Bearer {}", login.token),
            )],
            body: None,
        })
        .unwrap();
    assert_eq!(account.status, 200);
    let refused = host
        .send(&HttpRequest {
            method: Method::Post,
            url: format!(
                "{}/api/Plugin/authenticate?apiKey=not-a-key&pluginName=Ito",
                disposable_url()
            ),
            headers: Vec::new(),
            body: None,
        })
        .unwrap();
    assert_eq!(refused.status, 401);
}
