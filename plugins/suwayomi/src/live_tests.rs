//! Opt-in integration against an explicitly disposable loopback server, never the main server.

use crate::api19;
use crate::host::{Host, HttpRequest, SessionMemory};
use crate::testing::FakeHost;
use crate::{actions, backups, gql::Client, management, sync};
use ito_rs::actions::{
    ActionContinuation, ActionOutcome, ActionRequest, ActionTarget, HostStep, HostStepResult,
    HttpReceipt, SecretValue,
};
use ito_rs::net::NetResponse;
use ito_rs::sync::{
    ChapterRef, PullScope, ReadOrigin, SyncEvent, SyncEventEnvelope, SyncPullRequest,
    SyncPushRequest, SyncTopic,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Write;
use std::process::{Command, Stdio};

struct LiveHost {
    settings: FakeHost,
}
impl Host for LiveHost {
    fn now_ms(&self) -> i64 {
        self.settings.now_ms()
    }
    fn get_setting(&self, key: &str) -> ito_rs::Result<Option<String>> {
        self.settings.get_setting(key)
    }
    fn set_secret(&self, key: &str, value: &str) {
        self.settings.set_secret(key, value);
    }
    fn remove_secret(&self, key: &str) {
        self.settings.remove_secret(key);
    }
    fn preferred_languages(&self) -> Vec<String> {
        vec!["en".into()]
    }
    fn with_memory<R>(&self, f: impl FnOnce(&mut SessionMemory) -> R) -> R {
        self.settings.with_memory(f)
    }
    fn send(&self, request: &HttpRequest) -> ito_rs::Result<NetResponse> {
        let mut command = Command::new("curl");
        command.args([
            "--silent",
            "--show-error",
            "--include",
            "--max-time",
            "20",
            "--request",
            match request.method {
                crate::host::Method::Get => "GET",
                crate::host::Method::Post => "POST",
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
            .map_err(|_| ito_rs::Error::Net("disposable transport failed".into()))?;
        if let Some(body) = &request.body {
            child
                .stdin
                .take()
                .ok_or_else(|| ito_rs::Error::Net("missing transport pipe".into()))?
                .write_all(body)
                .map_err(|_| ito_rs::Error::Net("disposable transport failed".into()))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|_| ito_rs::Error::Net("disposable transport failed".into()))?;
        if !output.status.success() {
            return Err(ito_rs::Error::Net("disposable transport failed".into()));
        }
        let separator = output
            .stdout
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| ito_rs::Error::Net("invalid disposable response".into()))?;
        let headers = std::str::from_utf8(&output.stdout[..separator])
            .map_err(|_| ito_rs::Error::Net("invalid disposable response".into()))?;
        let status = headers
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| ito_rs::Error::Net("invalid disposable status".into()))?;
        Ok(NetResponse {
            status,
            headers: headers
                .lines()
                .skip(1)
                .filter_map(|line| line.split_once(':'))
                .map(|(key, value)| (key.into(), value.trim().into()))
                .collect(),
            body: output.stdout[separator + 4..].to_vec(),
        })
    }
}

fn action(id: &str, target: ActionTarget) -> ActionRequest {
    ActionRequest {
        v: 1,
        now_ms: 1_796_460_000_000,
        target,
        action_id: id.into(),
        inputs: BTreeMap::new(),
        confirmed: true,
        invocation_id: Some(format!("disposable-{id}")),
        continuation: None,
    }
}

/// Uses only the documented top-level Upload recipe in the native test adapter.
fn transfer(step: HostStep, path: &std::path::Path) -> HostStepResult {
    match step {
        HostStep::PickFile { .. } => HostStepResult::FilePicked {
            file: ito_rs::actions::ActionFile {
                handle: "native-fixture".into(),
                size_bytes: std::fs::metadata(path).unwrap().len(),
                media_type: Some("application/octet-stream".into()),
            },
        },
        HostStep::Download { request, .. } => {
            let mut command = Command::new("curl");
            command.args([
                "--silent",
                "--show-error",
                "--fail",
                "--max-time",
                "20",
                "--output",
                path.to_str().unwrap(),
                request.url.expose_secret(),
            ]);
            for (key, value) in request.headers {
                command.args(["--header", &format!("{key}: {}", value.expose_secret())]);
            }
            assert!(
                command
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .unwrap()
                    .success(),
                "native disposable download failed"
            );
            HostStepResult::Downloaded {
                file: ito_rs::actions::ActionFile {
                    handle: "native-fixture".into(),
                    size_bytes: std::fs::metadata(path).unwrap().len(),
                    media_type: Some("application/octet-stream".into()),
                },
                status: 200,
            }
        }
        HostStep::MultipartUpload {
            request,
            fields,
            file,
        } => {
            let mut command = Command::new("curl");
            command.args([
                "--silent",
                "--show-error",
                "--max-time",
                "20",
                "--write-out",
                "\n%{http_code}",
                request.url.expose_secret(),
            ]);
            for (key, value) in request.headers {
                command.args(["--header", &format!("{key}: {}", value.expose_secret())]);
            }
            for field in fields {
                command.args([
                    "--form-string",
                    &format!("{}={}", field.name, field.value.expose_secret()),
                ]);
            }
            command.args([
                "--form",
                &format!(
                    "{}=@{};filename={};type={}",
                    file.name,
                    path.to_str().unwrap(),
                    file.filename,
                    file.media_type
                ),
            ]);
            let output = command.stderr(Stdio::null()).output().unwrap();
            assert!(output.status.success(), "native disposable upload failed");
            let body = String::from_utf8(output.stdout).unwrap();
            let (body, status) = body.rsplit_once('\n').unwrap();
            HostStepResult::Uploaded {
                receipt: HttpReceipt {
                    status: status.parse().unwrap(),
                    content_type: Some("application/json".into()),
                    body_utf8: SecretValue::new(body.into()),
                },
            }
        }
        HostStep::Confirm { .. } => HostStepResult::Confirmed,
        // Sharing presentation is owned by the app; this adapter does not claim a share ran.
        _ => panic!("unsupported native integration step"),
    }
}

fn resume(mut request: ActionRequest, token: SecretValue, result: HostStepResult) -> ActionRequest {
    let step = request.continuation.as_ref().map_or(1, |c| c.step + 1);
    request.continuation = Some(ActionContinuation {
        step,
        token,
        result,
    });
    request
}

#[test]
#[ignore = "requires ITO_SUWAYOMI_DISPOSABLE_URL pointing to a seeded disposable server, never port 4567"]
fn disposable_sync_pages_actions_and_backup_roundtrip() {
    let url =
        std::env::var("ITO_SUWAYOMI_DISPOSABLE_URL").expect("explicit disposable server required");
    assert!(
        url.starts_with("http://127.0.0.1:") && !url.contains(":4567"),
        "main/non-loopback server refused"
    );
    let host = LiveHost {
        settings: FakeHost::new().setting("server_url", &url),
    };
    let client = Client::connect(&host).unwrap();
    let data = api19::query(
        &client,
        "query LiveFixture{mangas(first:1,order:[{by:ID}]){nodes{id sourceId url}}}",
        json!({}),
    )
    .unwrap();
    let node = &data["mangas"]["nodes"][0];
    let id = api19::int(node, "id").unwrap();
    let entry = ito_rs::sync::EntryRef {
        kind: ito_rs::sync::MediaKindWire::Manga,
        key: crate::keys::media_key(
            crate::keys::MangaId::new(id),
            api19::text(node, "sourceId").unwrap(),
            api19::text(node, "url").unwrap(),
        ),
    };
    let data = api19::query(
        &client,
        "query LiveChapters($id:Int!){chapters(condition:{mangaId:$id},first:1){nodes{id}}}",
        json!({"id":id}),
    )
    .unwrap();
    let chapter = ChapterRef {
        key: api19::int(&data["chapters"]["nodes"][0], "id")
            .unwrap()
            .to_string(),
        number: None,
    };
    api19::mutate(&client,"mutation LivePages($input:FetchChapterPagesInput!){fetchChapterPages(input:$input){chapter{id pageCount}}}",json!({"chapterId":api19::decimal(&chapter.key).unwrap()})).unwrap();
    let topics = vec![
        SyncTopic::Library,
        SyncTopic::Categories,
        SyncTopic::ReadState,
        SyncTopic::PageProgress,
        SyncTopic::Bookmarks,
    ];
    let events = vec![
        SyncEvent::LibraryAdded { at_ms: 0 },
        SyncEvent::ChapterRead {
            chapter: chapter.clone(),
            read: false,
            at_ms: 0,
            origin: ReadOrigin::Manual,
        },
        SyncEvent::PageProgress {
            chapter: chapter.clone(),
            page: 1,
            page_count: Some(5),
            at_ms: 0,
        },
        SyncEvent::Bookmark {
            chapter: chapter.clone(),
            bookmarked: true,
            at_ms: 0,
        },
        SyncEvent::ChapterRead {
            chapter: chapter.clone(),
            read: true,
            at_ms: 0,
            origin: ReadOrigin::Manual,
        },
    ];
    let pushed = sync::push(
        &host,
        &SyncPushRequest {
            v: 1,
            now_ms: 0,
            entry: entry.clone(),
            events: events
                .into_iter()
                .enumerate()
                .map(|(i, event)| SyncEventEnvelope {
                    id: u64::try_from(i).unwrap(),
                    event,
                })
                .collect(),
        },
    )
    .unwrap();
    assert!(
        pushed.results.iter().all(|r| matches!(
            r.outcome,
            ito_rs::sync::EventOutcome::Ok | ito_rs::sync::EventOutcome::AlreadyApplied
        )),
        "disposable sync did not acknowledge all events"
    );
    let pull = SyncPullRequest {
        v: 1,
        now_ms: 0,
        scope: PullScope::Entry,
        entry: Some(entry.clone()),
        topics,
        cursor: None,
        limit: 100,
        watermark: None,
    };
    let before = sync::pull(&host, &pull).unwrap();
    assert!(before.entries[0].chapters_complete);
    let path = std::env::temp_dir().join(format!("suwayomi-ito19-{}.tachibk", std::process::id()));
    let export = action("backup.export", ActionTarget::Source);
    let exported = backups::run(&client, &export).unwrap();
    let ActionOutcome::NeedsHostStep { step, token } = exported.outcome else {
        panic!("missing download step");
    };
    let downloaded = transfer(step, &path);
    let request = resume(export, token, downloaded);
    let shared = backups::run(&client, &request).unwrap();
    assert!(matches!(
        shared.outcome,
        ActionOutcome::NeedsHostStep {
            step: HostStep::ShareFile { .. },
            ..
        }
    ));
    // Deliberately diverge the state before restore, then compare a fresh complete snapshot.
    let change = SyncPushRequest {
        v: 1,
        now_ms: 0,
        entry: entry.clone(),
        events: vec![
            SyncEventEnvelope {
                id: 50,
                event: SyncEvent::ChapterRead {
                    chapter: chapter.clone(),
                    read: false,
                    at_ms: 0,
                    origin: ReadOrigin::Manual,
                },
            },
            SyncEventEnvelope {
                id: 51,
                event: SyncEvent::Bookmark {
                    chapter: chapter.clone(),
                    bookmarked: false,
                    at_ms: 0,
                },
            },
        ],
    };
    let changed = sync::push(&host, &change).unwrap();
    assert!(
        changed
            .results
            .iter()
            .all(|r| r.outcome == ito_rs::sync::EventOutcome::Ok)
    );
    let mut request = action("backup.restore", ActionTarget::Source);
    let result = loop {
        let result = backups::run(&client, &request).unwrap();
        match result.outcome.clone() {
            ActionOutcome::NeedsHostStep { token, step } => {
                request = resume(request, token, transfer(step, &path))
            }
            _ => break result,
        }
    };
    assert_eq!(result.outcome, ActionOutcome::Started);
    let ito_rs::actions::ActionEffect::OpenPage { params, .. } = &result.effects[0] else {
        panic!("restore status navigation missing");
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let status = api19::query(
            &client,
            "query LiveRestore($id:String!){restoreStatus(id:$id){state}}",
            json!({"id":params["job"]}),
        )
        .unwrap();
        match status["restoreStatus"]["state"].as_str() {
            Some("SUCCESS") => break,
            Some("FAILURE") => panic!("server restore failed"),
            Some(
                "RESTORING_SETTINGS"
                | "RESTORING_META"
                | "RESTORING_MANGA"
                | "RESTORING_CATEGORIES",
            ) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "server restore did not reach a terminal state"
                );
                // Observe a remote job; elapsed time itself never establishes completion.
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            _ => panic!("unknown server restore state"),
        }
    }
    let after = sync::pull(&host, &pull).unwrap();
    assert_eq!(
        before.entries, after.entries,
        "restored chapter state must equal the exported state"
    );
    std::fs::remove_file(path).unwrap();
    for entry in management::index().entries {
        let page = management::page(
            &host,
            &ito_rs::pages::PageRequest {
                v: 1,
                now_ms: 0,
                page_id: entry.id,
                params: BTreeMap::new(),
                cursor: None,
                query: None,
                filters: BTreeMap::new(),
                limit: 100,
            },
        )
        .unwrap();
        use ito_rs::wire::Envelope;
        page.validate().unwrap();
    }
    let refresh = action(
        "entry.refresh",
        ActionTarget::Entry {
            entry: entry.clone(),
        },
    );
    assert_eq!(
        actions::run(&host, refresh).unwrap().outcome,
        ActionOutcome::Done
    );
    let removed = sync::push(
        &host,
        &SyncPushRequest {
            v: 1,
            now_ms: 0,
            entry,
            events: vec![SyncEventEnvelope {
                id: 60,
                event: SyncEvent::LibraryRemoved { at_ms: 0 },
            }],
        },
    )
    .unwrap();
    assert_eq!(removed.results[0].outcome, ito_rs::sync::EventOutcome::Ok);
}

#[test]
#[ignore = "requires the seeded disposable server and explicit network access to its chosen extension store"]
fn disposable_categories_download_queue_updates_and_preferences() {
    let url =
        std::env::var("ITO_SUWAYOMI_DISPOSABLE_URL").expect("explicit disposable server required");
    assert!(
        url.starts_with("http://127.0.0.1:") && !url.contains(":4567"),
        "main/non-loopback server refused"
    );
    let host = LiveHost {
        settings: FakeHost::new().setting("server_url", &url),
    };
    let client = Client::connect(&host).unwrap();
    let data = api19::query(
        &client,
        "query LiveFixture{mangas(first:1,order:[{by:ID}]){nodes{id sourceId url}}}",
        json!({}),
    )
    .unwrap();
    let node = &data["mangas"]["nodes"][0];
    let id = api19::int(node, "id").unwrap();
    let entry = ito_rs::sync::EntryRef {
        kind: ito_rs::sync::MediaKindWire::Manga,
        key: crate::keys::media_key(
            crate::keys::MangaId::new(id),
            api19::text(node, "sourceId").unwrap(),
            api19::text(node, "url").unwrap(),
        ),
    };
    let mut ids = Vec::new();
    for name in ["Ito managed fixture", "Ito unrelated fixture"] {
        let existing = sync::categories(&client).unwrap();
        let id = if let Some(category) = existing.iter().find(|c| c.name == name) {
            api19::decimal(&category.id).unwrap()
        } else {
            let data=api19::mutate(&client,"mutation LiveCategory($input:CreateCategoryInput!){createCategory(input:$input){category{id}}}",json!({"name":name})).unwrap();
            api19::int(&data["createCategory"]["category"], "id").unwrap()
        };
        ids.push(id);
    }
    let mut membership = SyncPushRequest {
        v: 1,
        now_ms: 0,
        entry: entry.clone(),
        events: vec![SyncEventEnvelope {
            id: 1,
            event: SyncEvent::LibraryAdded { at_ms: 0 },
        }],
    };
    sync::push(&host, &membership).unwrap();
    let mut move_category = action(
        "category.move",
        ActionTarget::Entry {
            entry: entry.clone(),
        },
    );
    move_category.inputs.insert(
        "categories".into(),
        ito_rs::actions::InputValue::MultiSelect {
            values: ids.iter().map(i32::to_string).collect(),
        },
    );
    actions::run(&host, move_category).unwrap();
    membership.events = vec![SyncEventEnvelope {
        id: 2,
        event: SyncEvent::CategoriesChanged {
            categories: Vec::new(),
            managed_remote_ids: Some(vec![ids[0].to_string()]),
        },
    }];
    let response = sync::push(&host, &membership).unwrap();
    assert_eq!(response.results[0].outcome, ito_rs::sync::EventOutcome::Ok);
    let state = api19::manga(&client, &entry).unwrap();
    assert!(
        state.categories.nodes.iter().any(|c| c.id == ids[1]),
        "unmanaged remote category must survive"
    );
    assert!(!state.categories.nodes.iter().any(|c| c.id == ids[0]));
    let data = api19::query(
        &client,
        "query LiveQueueChapters($id:Int!){chapters(condition:{mangaId:$id},first:2){nodes{id}}}",
        json!({"id":id}),
    )
    .unwrap();
    let chapters: Vec<ChapterRef> = data["chapters"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| ChapterRef {
            key: api19::int(c, "id").unwrap().to_string(),
            number: None,
        })
        .collect();
    let target = ActionTarget::Chapters {
        entry: entry.clone(),
        chapters: chapters.clone(),
    };
    let page_target = ActionTarget::Page {
        page_id: "downloads".into(),
        params: BTreeMap::new(),
    };
    actions::run(&host, action("download.stop", page_target.clone())).unwrap();
    actions::run(&host, action("download.clear", page_target.clone())).unwrap();
    assert_eq!(
        actions::run(&host, action("download.enqueue", target.clone()))
            .unwrap()
            .outcome,
        ActionOutcome::Started
    );
    assert_eq!(
        actions::run(&host, action("download.dequeue", target.clone()))
            .unwrap()
            .outcome,
        ActionOutcome::Done
    );
    actions::run(&host, action("download.enqueue", target.clone())).unwrap();
    let mut reorder = action(
        "download.reorder",
        ActionTarget::Row {
            page_id: "downloads".into(),
            row_id: chapters.last().unwrap().key.clone(),
            params: BTreeMap::new(),
        },
    );
    reorder.inputs.insert(
        "position".into(),
        ito_rs::actions::InputValue::Number { value: 0.0 },
    );
    // This server starts and immediately drains Local-source items on reorder. An empty
    // returned queue is not acknowledgment of the requested position.
    assert!(
        actions::run(&host, reorder).is_err(),
        "do not turn an empty reorder response into success"
    );
    let queue = api19::query(&client, actions::DOWNLOADS, json!({})).unwrap();
    assert!(
        queue["downloadStatus"]["queue"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        actions::run(&host, action("download.delete", target))
            .unwrap()
            .outcome,
        ActionOutcome::Done,
        "the server acknowledged cleanup; this does not claim files previously existed"
    );
    let updates = ActionTarget::Page {
        page_id: "updates".into(),
        params: BTreeMap::new(),
    };
    assert_eq!(
        actions::run(&host, action("update.start", updates.clone()))
            .unwrap()
            .outcome,
        ActionOutcome::Started
    );
    actions::run(&host, action("update.stop", updates)).unwrap();
    let stores = ActionTarget::Page {
        page_id: "stores".into(),
        params: BTreeMap::new(),
    };
    let store_url = "https://github.com/keiyoushi/extensions/raw/repo/index.pb";
    let mut add = action("store.add", stores.clone());
    add.inputs.insert(
        "url".into(),
        ito_rs::actions::InputValue::Text {
            value: store_url.into(),
        },
    );
    actions::run(&host, add).unwrap();
    actions::run(&host, action("extension.refresh", stores)).unwrap();
    let package = "eu.kanade.tachiyomi.extension.all.mangadex";
    let extension = ActionTarget::Row {
        page_id: "extensions".into(),
        row_id: package.into(),
        params: BTreeMap::new(),
    };
    actions::run(&host, action("extension.install", extension.clone())).unwrap();
    assert_eq!(
        actions::run(&host, action("extension.update", extension.clone()))
            .unwrap()
            .outcome,
        ActionOutcome::NoChange,
        "the fixture store has no newer version"
    );
    let source = "2499283573021220255";
    let prefs = crate::preferences::read(&client, source).unwrap();
    assert!(
        !prefs.is_empty(),
        "real source exposes its preference array"
    );
    for (key, kind, value) in [
        (
            "dataSaverV5_en",
            "SwitchPreference",
            ito_rs::actions::InputValue::Toggle { value: true },
        ),
        (
            "thumbnailQuality_en",
            "ListPreference",
            ito_rs::actions::InputValue::Choice {
                value: ".256.jpg".into(),
            },
        ),
        (
            "originalLanguage_en",
            "MultiSelectListPreference",
            ito_rs::actions::InputValue::MultiSelect {
                values: vec!["ja".into()],
            },
        ),
        (
            "blockedGroups_en",
            "EditTextPreference",
            ito_rs::actions::InputValue::Secret {
                value: SecretValue::new("ito-synthetic-preference".into()),
            },
        ),
    ] {
        let row_id = format!("pref.{}", crate::keys::identity_digest(&[key, kind]));
        let mut edit = action(
            "preference.edit",
            ActionTarget::Row {
                page_id: "preferences".into(),
                row_id,
                params: BTreeMap::from([("source".into(), source.into())]),
            },
        );
        edit.inputs.insert("value".into(), value);
        let result = actions::run(&host, edit).unwrap();
        assert!(matches!(
            result.outcome,
            ActionOutcome::Done | ActionOutcome::NoChange
        ));
    }
    actions::run(&host, action("extension.uninstall", extension)).unwrap();
    let remove = action(
        "store.remove",
        ActionTarget::Row {
            page_id: "stores".into(),
            row_id: crate::keys::identity_digest(&[store_url]),
            params: BTreeMap::new(),
        },
    );
    assert_eq!(
        actions::run(&host, remove).unwrap().outcome,
        ActionOutcome::Done
    );
}

#[test]
#[ignore = "requires a seeded disposable server and network access to the authorized MangaDex fixture"]
fn disposable_remote_download_start_stop_reorder_clear_and_cleanup() {
    let url =
        std::env::var("ITO_SUWAYOMI_DISPOSABLE_URL").expect("explicit disposable server required");
    assert!(
        url.starts_with("http://127.0.0.1:") && !url.contains(":4567"),
        "main/non-loopback server refused"
    );
    let host = LiveHost {
        settings: FakeHost::new().setting("server_url", &url),
    };
    let client = Client::connect(&host).unwrap();
    let store_url = "https://github.com/keiyoushi/extensions/raw/repo/index.pb";
    let extension = ActionTarget::Row {
        page_id: "extensions".into(),
        row_id: "eu.kanade.tachiyomi.extension.all.mangadex".into(),
        params: BTreeMap::new(),
    };
    let mut add = action(
        "store.add",
        ActionTarget::Page {
            page_id: "stores".into(),
            params: BTreeMap::new(),
        },
    );
    add.inputs.insert(
        "url".into(),
        ito_rs::actions::InputValue::Text {
            value: store_url.into(),
        },
    );
    actions::run(&host, add).unwrap();
    actions::run(&host, action("extension.install", extension.clone())).unwrap();
    // These known synthetic fixture edits from the preference case must not interfere
    // with source fetching; positions are still derived freshly by the real editor.
    for (key, kind, value) in [
        (
            "blockedGroups_en",
            "EditTextPreference",
            ito_rs::actions::InputValue::Secret {
                value: SecretValue::new(String::new()),
            },
        ),
        (
            "originalLanguage_en",
            "MultiSelectListPreference",
            ito_rs::actions::InputValue::MultiSelect { values: Vec::new() },
        ),
    ] {
        let mut edit = action(
            "preference.edit",
            ActionTarget::Row {
                page_id: "preferences".into(),
                row_id: format!("pref.{}", crate::keys::identity_digest(&[key, kind])),
                params: BTreeMap::from([("source".into(), "2499283573021220255".into())]),
            },
        );
        edit.inputs.insert("value".into(), value);
        actions::run(&host, edit).unwrap();
    }
    let data=api19::mutate(&client,"mutation LiveRemoteBrowse($input:FetchSourceMangaInput!){fetchSourceManga(input:$input){mangas{id sourceId url}}}",json!({"source":"2499283573021220255","type":"POPULAR","page":1})).unwrap();
    let node = &data["fetchSourceManga"]["mangas"][0];
    let id = api19::int(node, "id").unwrap();
    let entry = ito_rs::sync::EntryRef {
        kind: ito_rs::sync::MediaKindWire::Manga,
        key: crate::keys::media_key(
            crate::keys::MangaId::new(id),
            api19::text(node, "sourceId").unwrap(),
            api19::text(node, "url").unwrap(),
        ),
    };
    api19::mutate(&client,"mutation LiveRemoteRefresh($input:FetchMangaAndChaptersInput!){fetchMangaAndChapters(input:$input){manga{id}}}",json!({"id":id,"fetchManga":true,"fetchChapters":true})).unwrap();
    let data=api19::query(&client,"query LiveRemoteChapters($id:Int!){chapters(condition:{mangaId:$id},first:2,order:[{by:ID}]){nodes{id}}}",json!({"id":id})).unwrap();
    let chapters: Vec<ChapterRef> = data["chapters"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| ChapterRef {
            key: api19::int(c, "id").unwrap().to_string(),
            number: None,
        })
        .collect();
    assert_eq!(
        chapters.len(),
        2,
        "fixture needs two server-backed chapters"
    );
    let target = ActionTarget::Chapters {
        entry,
        chapters: chapters.clone(),
    };
    let downloads = ActionTarget::Page {
        page_id: "downloads".into(),
        params: BTreeMap::new(),
    };
    actions::run(&host, action("download.stop", downloads.clone())).unwrap();
    actions::run(&host, action("download.clear", downloads.clone())).unwrap();
    actions::run(&host, action("download.delete", target.clone())).unwrap();
    assert_eq!(
        actions::run(&host, action("download.enqueue", target.clone()))
            .unwrap()
            .outcome,
        ActionOutcome::Started
    );
    let started = actions::run(&host, action("download.start", downloads.clone())).unwrap();
    assert!(matches!(
        started.outcome,
        ActionOutcome::Started | ActionOutcome::NoChange
    ));
    let running = api19::query(&client, actions::DOWNLOADS, json!({})).unwrap();
    assert_eq!(
        running["downloadStatus"]["state"], "STARTED",
        "the actual server, not elapsed time, acknowledges the running downloader"
    );
    let page = management::page(
        &host,
        &ito_rs::pages::PageRequest {
            v: 1,
            now_ms: 0,
            page_id: "downloads".into(),
            params: BTreeMap::new(),
            cursor: None,
            query: None,
            filters: BTreeMap::new(),
            limit: 100,
        },
    )
    .unwrap();
    assert!(
        !page.sections[0].rows.is_empty(),
        "real server download queue remains observable"
    );
    let mut reorder = action(
        "download.reorder",
        ActionTarget::Row {
            page_id: "downloads".into(),
            row_id: chapters[1].key.clone(),
            params: BTreeMap::new(),
        },
    );
    reorder.inputs.insert(
        "position".into(),
        ito_rs::actions::InputValue::Number { value: 0.0 },
    );
    let reordered = actions::run(&host, reorder).unwrap();
    assert!(matches!(
        reordered.outcome,
        ActionOutcome::Done | ActionOutcome::NoChange
    ));
    actions::run(&host, action("download.stop", downloads.clone())).unwrap();
    actions::run(&host, action("download.clear", downloads)).unwrap();
    assert_eq!(
        actions::run(&host, action("download.delete", target))
            .unwrap()
            .outcome,
        ActionOutcome::Done
    );
    actions::run(&host, action("extension.uninstall", extension)).unwrap();
    let remove = action(
        "store.remove",
        ActionTarget::Row {
            page_id: "stores".into(),
            row_id: crate::keys::identity_digest(&[store_url]),
            params: BTreeMap::new(),
        },
    );
    actions::run(&host, remove).unwrap();
}
