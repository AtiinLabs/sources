//! Boundary tests for scoped sync, typed preferences, tracker drafts and host transfers.

use crate::host::Method;
use crate::testing::{FakeHost, GRAPHQL};
use crate::{actions, api19, backups, gql::Client, management, preferences, sync, trackers};
use ito_rs::actions::{
    ActionContinuation, ActionFile, ActionOutcome, ActionRequest, ActionResult, ActionTarget,
    HostStep, HostStepResult, HttpReceipt, InputValue, SecretValue,
};
use ito_rs::pages::PageRequest;
use ito_rs::sync::{
    ChapterRef, EntryRef, EventOutcome, MediaKindWire, PullScope, ReadOrigin, SyncEvent,
    SyncEventEnvelope, SyncPullRequest, SyncPushRequest, SyncTopic,
};
use ito_rs::wire::Envelope;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn entry() -> EntryRef {
    EntryRef {
        kind: MediaKindWire::Manga,
        key: crate::keys::media_key(crate::keys::MangaId::new(1), "0", "/synthetic"),
    }
}
fn connection(nodes: Value) -> Value {
    json!({"nodes":nodes,"totalCount":nodes.as_array().unwrap().len(),"pageInfo":{"hasNextPage":false,"endCursor":null}})
}
fn manga() -> Value {
    json!({"id":1,"sourceId":"0","url":"/synthetic","title":"Synthetic series","status":"ONGOING","inLibrary":true,"inLibraryAt":"100","categories":connection(json!([{ "id":2,"name":"Unmanaged"},{"id":3,"name":"Managed"}]))})
}
fn chapter() -> Value {
    json!({"id":5,"mangaId":1,"chapterNumber":1.0,"isRead":false,"isBookmarked":false,"isDownloaded":false,"lastPageRead":0,"pageCount":5,"lastReadAt":"100","manga":{"id":1,"sourceId":"0","url":"/synthetic"}})
}
fn host() -> FakeHost {
    FakeHost::configured()
        .graphql(
            &["query PlatformManga"],
            json!({"data":{"manga":manga()}}).to_string(),
        )
        .graphql(
            &["query PlatformChapter("],
            json!({"data":{"chapter":chapter()}}).to_string(),
        )
}
fn event(event: SyncEvent) -> SyncPushRequest {
    SyncPushRequest {
        v: 1,
        now_ms: 100_000,
        entry: entry(),
        events: vec![SyncEventEnvelope { id: 1, event }],
    }
}
fn chapter_ref() -> ChapterRef {
    ChapterRef {
        key: "5".into(),
        number: Some(1.0),
    }
}
fn request(id: &str, target: ActionTarget) -> ActionRequest {
    ActionRequest {
        v: 1,
        now_ms: 1_796_460_000_000,
        target,
        action_id: id.into(),
        inputs: BTreeMap::new(),
        confirmed: true,
        invocation_id: Some("synthetic-invocation".into()),
        continuation: None,
    }
}
fn page_request(id: &str) -> PageRequest {
    PageRequest {
        v: 1,
        now_ms: 0,
        page_id: id.into(),
        params: BTreeMap::new(),
        cursor: None,
        query: None,
        filters: BTreeMap::new(),
        limit: 100,
    }
}

#[test]
fn declaration_names_only_explicit_account_settings() {
    let site = api19::site();
    site.validate().unwrap();
    let origin = site.user_origin.unwrap();
    assert_eq!(origin.setting_id, "server_url");
    assert_eq!(
        origin.account_setting_ids,
        ["auth_mode", "username", "password"]
    );
    assert_eq!(origin.account_label_setting_id.as_deref(), Some("username"));
    sync::info().validate().unwrap();
    management::index().validate().unwrap();
}

#[test]
fn first_page_is_known_and_does_not_send_an_automatic_reset() {
    let host = host();
    let result = sync::push(
        &host,
        &event(SyncEvent::PageProgress {
            chapter: chapter_ref(),
            page: 0,
            page_count: Some(5),
            at_ms: 0,
        }),
    )
    .unwrap();
    assert_eq!(result.results[0].outcome, EventOutcome::AlreadyApplied);
    assert_eq!(host.requests().len(), 1);
}

#[test]
fn progress_acknowledgment_must_persist_the_requested_page() {
    let host = host().graphql(
        &["mutation PlatformUpdateChapter"],
        json!({"data":{"updateChapter":{"chapter":chapter()}}}).to_string(),
    );
    let result = sync::push(
        &host,
        &event(SyncEvent::PageProgress {
            chapter: chapter_ref(),
            page: 3,
            page_count: Some(5),
            at_ms: 0,
        }),
    )
    .unwrap();
    assert_eq!(result.results[0].outcome, EventOutcome::Error);
    let body = host.graphql_bodies().pop().unwrap();
    assert_eq!(
        body["variables"]["input"]["patch"],
        json!({"lastPageRead":3})
    );
}

#[test]
fn explicit_unread_is_distinct_from_automatic_progress() {
    let mut read = chapter();
    read["isRead"] = json!(true);
    let host = FakeHost::configured()
        .graphql(
            &["query PlatformChapter("],
            json!({"data":{"chapter":read}}).to_string(),
        )
        .graphql(
            &["mutation PlatformUpdateChapter"],
            json!({"data":{"updateChapter":{"chapter":chapter()}}}).to_string(),
        );
    let result = sync::push(
        &host,
        &event(SyncEvent::ChapterRead {
            chapter: chapter_ref(),
            read: false,
            at_ms: 0,
            origin: ReadOrigin::Manual,
        }),
    )
    .unwrap();
    assert_eq!(result.results[0].outcome, EventOutcome::Ok);
    assert_eq!(
        host.graphql_bodies().last().unwrap()["variables"]["input"]["patch"],
        json!({"isRead":false})
    );
}

#[test]
fn foreign_chapter_is_rejected_before_any_write() {
    let mut foreign = chapter();
    foreign["mangaId"] = json!(2);
    let host = FakeHost::configured().graphql(
        &["query PlatformChapter("],
        json!({"data":{"chapter":foreign}}).to_string(),
    );
    let result = sync::push(
        &host,
        &event(SyncEvent::Bookmark {
            chapter: chapter_ref(),
            bookmarked: true,
            at_ms: 0,
        }),
    )
    .unwrap();
    assert_eq!(result.results[0].outcome, EventOutcome::Error);
    assert_eq!(host.requests().len(), 1);
}

#[test]
fn empty_managed_category_delta_preserves_unrelated_and_virtual_categories() {
    let host=host().graphql(&["query PlatformCategoryList"],json!({"data":{"categories":connection(json!([{"id":0,"name":"Default"},{"id":2,"name":"Unmanaged"},{"id":3,"name":"Managed"}]))}}).to_string()).graphql(&["mutation PlatformCategories"],json!({"data":{"updateMangaCategories":{"manga":{"id":1,"categories":connection(json!([{"id":2,"name":"Unmanaged"}]))}}}}).to_string());
    let result = sync::push(
        &host,
        &event(SyncEvent::CategoriesChanged {
            categories: vec![],
            managed_remote_ids: Some(vec!["3".into()]),
        }),
    )
    .unwrap();
    assert_eq!(result.results[0].outcome, EventOutcome::Ok);
    let bodies = host.graphql_bodies();
    let patch = &bodies.last().unwrap()["variables"]["input"]["patch"];
    assert_eq!(
        patch,
        &json!({"addToCategories":[],"removeFromCategories":[3]})
    );
}

#[test]
fn no_category_ownership_never_authorizes_removal() {
    let host=host().graphql(&["query PlatformCategoryList"],json!({"data":{"categories":connection(json!([{"id":2,"name":"Unmanaged"},{"id":3,"name":"Managed"}]))}}).to_string());
    let result = sync::push(
        &host,
        &event(SyncEvent::CategoriesChanged {
            categories: vec![],
            managed_remote_ids: None,
        }),
    )
    .unwrap();
    assert_eq!(result.results[0].outcome, EventOutcome::AlreadyApplied);
}

#[test]
fn pull_preserves_false_zero_unknown_and_seconds_to_milliseconds() {
    let host = host().graphql(
        &["query PlatformChapters("],
        json!({"data":{"chapters":connection(json!([chapter()]))}}).to_string(),
    );
    let request = SyncPullRequest {
        v: 1,
        now_ms: 0,
        scope: PullScope::Entry,
        entry: Some(entry()),
        topics: vec![
            SyncTopic::ReadState,
            SyncTopic::PageProgress,
            SyncTopic::Bookmarks,
            SyncTopic::Library,
        ],
        cursor: None,
        limit: 100,
        watermark: None,
    };
    let pulled = sync::pull(&host, &request).unwrap();
    pulled.validate().unwrap();
    let state = &pulled.entries[0];
    assert!(state.chapters_complete);
    assert_eq!(state.library_added_at_ms, Some(100_000));
    assert_eq!(state.chapters[0].read, Some(false));
    assert_eq!(state.chapters[0].last_page, Some(0));
    assert_eq!(state.chapters[0].bookmarked, Some(false));
    assert_eq!(state.chapters[0].read_at_ms, Some(100_000));
}

#[test]
fn failed_mutation_is_never_replayed_and_blocks_remaining_events() {
    let host = host().fail(Method::Post, GRAPHQL, &["mutation PlatformUpdateChapter"]);
    let mut request = event(SyncEvent::Bookmark {
        chapter: chapter_ref(),
        bookmarked: true,
        at_ms: 0,
    });
    request.events.push(SyncEventEnvelope {
        id: 2,
        event: SyncEvent::LibraryRemoved { at_ms: 0 },
    });
    let response = sync::push(&host, &request).unwrap();
    assert!(
        response
            .results
            .iter()
            .all(|r| r.outcome == EventOutcome::Error)
    );
    assert_eq!(
        host.requests().len(),
        2,
        "one read plus exactly one transmitted mutation"
    );
}

fn preference(kind: &str, key: &str) -> Value {
    json!({"__typename":kind,"key":key,"title":"Synthetic preference","enabled":true,"visible":true,"boolValue":false,"boolDefault":false,"textValue":"synthetic-secret-value","listValue":"a","listDefault":"a","multiValue":[],"multiDefault":[],"entries":["A","B"],"entryValues":["a","b"]})
}
fn preferences_response(prefs: Vec<Value>) -> String {
    json!({"data":{"source":{"id":"0","preferences":prefs}}}).to_string()
}

#[test]
fn text_preferences_are_secret_and_never_read_back_into_pages() {
    let host = FakeHost::configured().graphql(
        &["query PlatformPreferences"],
        preferences_response(vec![preference("EditTextPreference", "ordinaryName")]),
    );
    let mut request = page_request("preferences");
    request.params.insert("source".into(), "0".into());
    let page = management::page(&host, &request).unwrap();
    let serialized = serde_json::to_string(&page).unwrap();
    assert!(!serialized.contains("synthetic-secret-value"));
    assert!(matches!(
        page.sections[0].rows[0].actions[0].inputs[0],
        ito_rs::actions::ActionInput::Secret { .. }
    ));
}

#[test]
fn preference_edit_derives_fresh_position_and_keeps_other_values_untouched() {
    for (kind, value, field, stored) in [
        (
            "SwitchPreference",
            InputValue::Toggle { value: true },
            "switchState",
            json!(true),
        ),
        (
            "CheckBoxPreference",
            InputValue::Toggle { value: true },
            "checkBoxState",
            json!(true),
        ),
        (
            "ListPreference",
            InputValue::Choice { value: "b".into() },
            "listState",
            json!("b"),
        ),
        (
            "MultiSelectListPreference",
            InputValue::MultiSelect {
                values: vec!["b".into()],
            },
            "multiSelectState",
            json!(["b"]),
        ),
        (
            "EditTextPreference",
            InputValue::Secret {
                value: SecretValue::new(String::new()),
            },
            "editTextState",
            json!(""),
        ),
    ] {
        let pref = preference(kind, "target");
        let mut after = pref.clone();
        let returned = match field {
            "switchState" | "checkBoxState" => "boolValue",
            "listState" => "listValue",
            "multiSelectState" => "multiValue",
            _ => "textValue",
        };
        after[returned] = stored.clone();
        let host = FakeHost::configured()
            .graphql(
                &["query PlatformPreferences"],
                preferences_response(vec![preference("SwitchPreference", "sibling"), pref]),
            )
            .graphql(
                &["query PlatformPreferences"],
                preferences_response(vec![preference("SwitchPreference", "sibling"), after]),
            )
            .graphql(
                &["mutation PlatformPreference"],
                json!({"data":{"updateSourcePreference":{"source":{"id":"0"}}}}).to_string(),
            );
        let client = Client::connect(&host).unwrap();
        let id = format!("pref.{}", crate::keys::identity_digest(&["target", kind]));
        let mut request = request("preference.edit", ActionTarget::Source);
        request.inputs.insert("value".into(), value);
        let result = preferences::run(&client, &request, "0", &id).unwrap();
        assert_eq!(result.outcome, ActionOutcome::Done);
        let write = host
            .graphql_bodies()
            .into_iter()
            .find(|body| {
                body["query"]
                    .as_str()
                    .unwrap()
                    .contains("mutation PlatformPreference")
            })
            .unwrap();
        let change = &write["variables"]["input"]["change"];
        assert_eq!(change["position"], 1);
        assert_eq!(change[field], stored);
        assert_eq!(
            change.as_object().unwrap().len(),
            2,
            "only the touched field is written"
        );
    }
}

fn file() -> ActionFile {
    ActionFile {
        handle: "host-file-capability".into(),
        size_bytes: 527,
        media_type: Some("application/octet-stream".into()),
    }
}
fn resume(
    mut request: ActionRequest,
    result: ActionResult,
    result_step: HostStepResult,
) -> ActionRequest {
    let ActionOutcome::NeedsHostStep { token, .. } = result.outcome else {
        panic!("expected native step");
    };
    let step = request.continuation.as_ref().map_or(1, |c| c.step + 1);
    request.inputs.clear();
    request.continuation = Some(ActionContinuation {
        step,
        token,
        result: result_step,
    });
    request
}
fn receipt(data: Value) -> HostStepResult {
    HostStepResult::Uploaded {
        receipt: HttpReceipt {
            status: 200,
            content_type: Some("application/json".into()),
            body_utf8: SecretValue::new(data.to_string()),
        },
    }
}

#[test]
fn backup_restore_requires_validation_confirmation_and_semantic_job_ack() {
    let host = FakeHost::configured();
    let client = Client::connect(&host).unwrap();
    let initial = request("backup.restore", ActionTarget::Source);
    let pick = backups::run(&client, &initial).unwrap();
    pick.validate().unwrap();
    let request = resume(initial, pick, HostStepResult::FilePicked { file: file() });
    let upload = backups::run(&client, &request).unwrap();
    upload.validate().unwrap();
    let ActionOutcome::NeedsHostStep {
        step: HostStep::MultipartUpload { fields, file, .. },
        ..
    } = &upload.outcome
    else {
        panic!("multipart validation required");
    };
    assert_eq!(file.name, "0");
    assert!(
        fields
            .iter()
            .any(|f| f.name == "map" && f.value.expose_secret() == "{\"0\":[\"variables.file\"]}")
    );
    let request = resume(
        request,
        upload,
        receipt(json!({"data":{"validateBackup":{"missingSources":[],"missingTrackers":[]}}})),
    );
    let confirm = backups::run(&client, &request).unwrap();
    assert!(matches!(
        confirm.outcome,
        ActionOutcome::NeedsHostStep {
            step: HostStep::Confirm { .. },
            ..
        }
    ));
    let request = resume(request, confirm, HostStepResult::Confirmed);
    let upload = backups::run(&client, &request).unwrap();
    let request = resume(
        request,
        upload,
        receipt(
            json!({"data":{"restoreBackup":{"id":"job-1","status":{"state":"RESTORING_MANGA","mangaProgress":1,"totalManga":4}}}}),
        ),
    );
    let result = backups::run(&client, &request).unwrap();
    result.validate().unwrap();
    assert_eq!(result.outcome, ActionOutcome::Started);
    assert!(
        matches!(&result.effects[0],ito_rs::actions::ActionEffect::OpenPage {page_id,..} if page_id=="restore")
    );
}

#[test]
fn uploaded_graphql_error_is_not_success_and_foreign_continuation_is_rejected() {
    let host = FakeHost::configured();
    let client = Client::connect(&host).unwrap();
    let initial = request("backup.validate", ActionTarget::Source);
    let pick = backups::run(&client, &initial).unwrap();
    let request = resume(initial, pick, HostStepResult::FilePicked { file: file() });
    let upload = backups::run(&client, &request).unwrap();
    let mut request = resume(
        request,
        upload,
        receipt(
            json!({"data":{"validateBackup":null},"errors":[{"message":"synthetic-secret-value"}]}),
        ),
    );
    assert!(backups::run(&client, &request).is_err());
    request.invocation_id = Some("different-invocation".into());
    assert!(backups::run(&client, &request).is_err());
}

#[test]
fn transfer_urls_cannot_escape_server_base_path() {
    let host = FakeHost::configured().setting("server_url", "https://s.test/server-a");
    let client = Client::connect(&host).unwrap();
    for url in [
        "https://s.test/server-b/api/graphql/files/backup/x",
        "https://evil.test/api/graphql/files/backup/x",
        "/server-a/../api/graphql/files/backup/x",
        "/server-a/api/graphql/files/backup/%2e%2e/x",
    ] {
        assert!(api19::transfer_url(&client, url).is_err());
    }
    assert_eq!(
        api19::transfer_url(&client, "/server-a/api/graphql/files/backup/x").unwrap(),
        "https://s.test/server-a/api/graphql/files/backup/x"
    );
}

fn tracker() -> Value {
    json!({"id":1,"name":"Synthetic tracker","isLoggedIn":true,"isTokenExpired":false,"authUrl":null,"supportsPrivateTracking":true,"supportsReadingDates":true,"supportsTrackDeletion":true,"scores":["0","8","9"],"statuses":[{"name":"Reading","value":1},{"name":"Rereading","value":7}]})
}
fn record() -> Value {
    json!({"id":20,"mangaId":1,"trackerId":1,"remoteId":"100","status":1,"lastChapterRead":10.0,"score":8.0,"displayScore":"8","startDate":"0","finishDate":"0","private":false})
}
fn tracker_host() -> FakeHost {
    let base = host();
    let binding = crate::settings::Config::load(&base).unwrap().identity();
    base.setting(
        "tracker.session.1",
        &json!({"binding":binding,"generation":"generation-a"}).to_string(),
    )
    .graphql(
        &["query PlatformTracker("],
        json!({"data":{"tracker":tracker()}}).to_string(),
    )
    .graphql(
        &["query PlatformTrackRecords"],
        json!({"data":{"trackRecords":connection(json!([record()]))}}).to_string(),
    )
}

#[test]
fn tracker_rating_only_omits_untouched_progress_status_and_dates() {
    let mut after = record();
    after["displayScore"] = json!("9");
    after["score"] = json!(9.0);
    let host = tracker_host().graphql(
        &["mutation PlatformTrackerEdit"],
        json!({"data":{"updateTrack":{"trackRecord":after}}}).to_string(),
    );
    let mut request = request(
        "tracker.edit.generation-a",
        ActionTarget::Row {
            page_id: "tracker_records".into(),
            row_id: "20".into(),
            params: BTreeMap::from([("manga".into(), entry().key)]),
        },
    );
    request
        .inputs
        .insert("score".into(), InputValue::Choice { value: "9".into() });
    assert_eq!(
        actions::run(&host, request).unwrap().outcome,
        ActionOutcome::Done
    );
    let body = host
        .graphql_bodies()
        .into_iter()
        .find(|b| {
            b["query"]
                .as_str()
                .unwrap()
                .contains("mutation PlatformTrackerEdit")
        })
        .unwrap();
    assert_eq!(
        body["variables"]["input"],
        json!({"recordId":20,"scoreString":"9"})
    );
}

#[test]
fn stale_tracker_generation_and_unsupported_native_score_never_dispatch() {
    for (generation, score) in [("old-generation", "9"), ("generation-a", "8.5")] {
        let host = tracker_host();
        let mut request = request(
            &format!("tracker.edit.{generation}"),
            ActionTarget::Row {
                page_id: "tracker_records".into(),
                row_id: "20".into(),
                params: BTreeMap::from([("manga".into(), entry().key)]),
            },
        );
        request.inputs.insert(
            "score".into(),
            InputValue::Choice {
                value: score.into(),
            },
        );
        assert!(actions::run(&host, request).is_err());
        assert!(
            host.graphql_bodies()
                .iter()
                .all(|b| !b["query"].as_str().unwrap().starts_with("mutation"))
        );
    }
}

#[test]
fn official_tracker_sign_in_handoff_uses_only_approved_server_base() {
    let host = tracker_host();
    let mut page = page_request("tracker");
    page.params.insert("tracker".into(), "1".into());
    let page = management::page(&host, &page).unwrap();
    page.validate().unwrap();
    assert!(page.sections[0].rows.iter().any(|r|matches!(&r.navigation,Some(ito_rs::pages::Navigation::ServerLink {relative_path}) if relative_path.is_empty())));
    assert!(
        trackers::auth_actions(1)
            .iter()
            .any(|a| a.id == "tracker.check")
    );
}

#[test]
fn an_unfetched_chapter_gets_real_page_count_and_a_fresh_preread_before_progress() {
    let mut unknown = chapter();
    unknown["pageCount"] = json!(-1);
    let mut advanced = chapter();
    advanced["lastPageRead"] = json!(2);
    let host = FakeHost::configured()
        .graphql(
            &["query PlatformChapter("],
            json!({"data":{"chapter":unknown}}).to_string(),
        )
        .graphql(
            &["query PlatformChapter("],
            json!({"data":{"chapter":chapter()}}).to_string(),
        )
        .graphql(
            &["mutation PlatformProgressPages"],
            json!({"data":{"fetchChapterPages":{"chapter":{"id":5,"mangaId":1,"pageCount":5}}}})
                .to_string(),
        )
        .graphql(
            &["mutation PlatformUpdateChapter"],
            json!({"data":{"updateChapter":{"chapter":advanced}}}).to_string(),
        );
    let result = sync::push(
        &host,
        &event(SyncEvent::PageProgress {
            chapter: chapter_ref(),
            page: 2,
            page_count: Some(5),
            at_ms: 0,
        }),
    )
    .unwrap();
    assert_eq!(result.results[0].outcome, EventOutcome::Ok);
    assert_eq!(
        host.operations(),
        [
            "query PlatformChapter",
            "mutation PlatformProgressPages",
            "query PlatformChapter",
            "mutation PlatformUpdateChapter"
        ]
    );
}

#[test]
fn captured_synthetic_server_fixture_maps_all_chapter_states() {
    // Captured from the disposable Suwayomi v2.4.2373 server, not a client implementation.
    let manga_fixture = include_str!("../tests/fixtures/platform_manga.json");
    let chapter_fixture = include_str!("../tests/fixtures/platform_chapters.json");
    let data: Value = serde_json::from_str(manga_fixture).unwrap();
    let manga = &data["data"]["manga"];
    let entry = EntryRef {
        kind: MediaKindWire::Manga,
        key: crate::keys::media_key(
            crate::keys::MangaId::new(api19::int(manga, "id").unwrap()),
            api19::text(manga, "sourceId").unwrap(),
            api19::text(manga, "url").unwrap(),
        ),
    };
    let host = FakeHost::configured()
        .graphql(&["query PlatformManga"], manga_fixture)
        .graphql(&["query PlatformChapters("], chapter_fixture);
    let pulled = sync::pull(
        &host,
        &SyncPullRequest {
            v: 1,
            now_ms: 0,
            scope: PullScope::Entry,
            entry: Some(entry),
            topics: vec![
                SyncTopic::Library,
                SyncTopic::ReadState,
                SyncTopic::PageProgress,
                SyncTopic::Bookmarks,
            ],
            cursor: None,
            limit: 1,
            watermark: None,
        },
    )
    .unwrap();
    pulled.validate().unwrap();
    let captured: Value = serde_json::from_str(chapter_fixture).unwrap();
    let nodes = captured["data"]["chapters"]["nodes"].as_array().unwrap();
    assert!(pulled.entries[0].chapters_complete);
    assert_eq!(pulled.entries[0].chapters.len(), nodes.len());
    for (state, node) in pulled.entries[0].chapters.iter().zip(nodes) {
        assert_eq!(state.read, node["isRead"].as_bool());
        assert_eq!(state.bookmarked, node["isBookmarked"].as_bool());
        if node["pageCount"].as_i64().unwrap() > 0 {
            assert_eq!(
                state.last_page,
                node["lastPageRead"]
                    .as_u64()
                    .map(|v| u32::try_from(v).unwrap())
            );
        } else {
            assert_eq!(state.last_page, None);
        }
    }
}

#[test]
fn cancelled_backup_step_never_reports_success_or_replays_a_transfer() {
    let host = FakeHost::configured();
    let client = Client::connect(&host).unwrap();
    let initial = request("backup.restore", ActionTarget::Source);
    let pick = backups::run(&client, &initial).unwrap();
    let request = resume(
        initial,
        pick,
        HostStepResult::Failed {
            code: ito_rs::actions::HostFailureCode::Cancelled,
            http_status: None,
            remote: ito_rs::actions::RemoteDisposition::Unknown,
        },
    );
    assert!(backups::run(&client, &request).is_err());
    assert!(
        host.requests().is_empty(),
        "cancellation never dispatches a restore"
    );
}

#[test]
fn tracker_credentials_acknowledgment_persists_only_an_opaque_login_generation() {
    let mut metadata = tracker();
    metadata["id"] = json!(3);
    let host=FakeHost::configured()
        .graphql(&["query PlatformTracker("],json!({"data":{"tracker":metadata}}).to_string())
        .graphql(&["mutation PlatformTrackerCredentials"],json!({"data":{"loginTrackerCredentials":{"isLoggedIn":true,"tracker":{"id":3,"isLoggedIn":true}}}}).to_string());
    let mut request = request(
        "tracker.credentials",
        ActionTarget::Row {
            page_id: "trackers".into(),
            row_id: "3".into(),
            params: BTreeMap::new(),
        },
    );
    request.inputs.insert(
        "username".into(),
        InputValue::Secret {
            value: SecretValue::new("synthetic-tracker-user".into()),
        },
    );
    request.inputs.insert(
        "password".into(),
        InputValue::Secret {
            value: SecretValue::new("synthetic-tracker-password".into()),
        },
    );
    assert_eq!(
        actions::run(&host, request).unwrap().outcome,
        ActionOutcome::Done
    );
    let stored = host.stored("tracker.session.3").unwrap();
    assert!(
        !stored.contains("synthetic-tracker-user")
            && !stored.contains("synthetic-tracker-password")
    );
    assert_eq!(host.secret_writes(), ["tracker.session.3"]);
}

#[test]
fn mismatched_tracker_login_acknowledgment_is_not_a_session() {
    let mut metadata = tracker();
    metadata["id"] = json!(3);
    let host=FakeHost::configured()
        .graphql(&["query PlatformTracker("],json!({"data":{"tracker":metadata}}).to_string())
        .graphql(&["mutation PlatformTrackerCredentials"],json!({"data":{"loginTrackerCredentials":{"isLoggedIn":true,"tracker":{"id":7,"isLoggedIn":true}}}}).to_string());
    let mut request = request(
        "tracker.credentials",
        ActionTarget::Row {
            page_id: "trackers".into(),
            row_id: "3".into(),
            params: BTreeMap::new(),
        },
    );
    request.inputs.insert(
        "username".into(),
        InputValue::Secret {
            value: SecretValue::new("synthetic-user".into()),
        },
    );
    request.inputs.insert(
        "password".into(),
        InputValue::Secret {
            value: SecretValue::new("synthetic-password".into()),
        },
    );
    assert!(actions::run(&host, request).is_err());
    assert!(host.stored("tracker.session.3").is_none());
}

#[test]
fn a_tracker_session_from_another_server_cannot_authorize_a_draft() {
    let host = tracker_host();
    let old = host.stored("tracker.session.1").unwrap();
    let other = FakeHost::configured()
        .setting("server_url", "https://other.example/base")
        .setting("tracker.session.1", &old);
    let client = Client::connect(&other).unwrap();
    let descriptor = trackers::bind_descriptor(&client, 1).unwrap();
    assert!(
        !descriptor.enabled,
        "a raw provider id never rebinds another server's draft"
    );
}

#[test]
fn unchanged_tracker_inputs_do_not_replay_remote_writes() {
    let host = tracker_host();
    let mut request = request(
        "tracker.edit.generation-a",
        ActionTarget::Row {
            page_id: "tracker_records".into(),
            row_id: "20".into(),
            params: BTreeMap::from([("manga".into(), entry().key)]),
        },
    );
    request
        .inputs
        .insert("score".into(), InputValue::Choice { value: "8".into() });
    assert_eq!(
        actions::run(&host, request).unwrap().outcome,
        ActionOutcome::NoChange
    );
    assert!(
        host.graphql_bodies()
            .iter()
            .all(|b| !b["query"].as_str().unwrap().starts_with("mutation"))
    );
}

#[test]
fn tracker_unbind_never_requests_remote_deletion_and_checks_actual_absence() {
    let host=host()
        .setting("tracker.session.1",&json!({"binding":crate::settings::Config::load(&FakeHost::configured()).unwrap().identity(),"generation":"generation-a"}).to_string())
        .graphql(&["query PlatformTracker("],json!({"data":{"tracker":tracker()}}).to_string())
        .graphql(&["query PlatformTrackRecords"],json!({"data":{"trackRecords":connection(json!([record()]))}}).to_string())
        .graphql(&["query PlatformTrackRecords"],json!({"data":{"trackRecords":connection(json!([]))}}).to_string())
        .graphql(&["mutation PlatformTrackerUnbind"],json!({"data":{"unbindTrack":{"trackRecord":record()}}}).to_string());
    let request = request(
        "tracker.unbind.generation-a",
        ActionTarget::Row {
            page_id: "tracker_records".into(),
            row_id: "20".into(),
            params: BTreeMap::from([("manga".into(), entry().key)]),
        },
    );
    assert_eq!(
        actions::run(&host, request).unwrap().outcome,
        ActionOutcome::Done
    );
    let write = host
        .graphql_bodies()
        .into_iter()
        .find(|b| b["query"].as_str().unwrap().starts_with("mutation"))
        .unwrap();
    assert_eq!(
        write["variables"]["input"],
        json!({"recordId":20,"deleteRemoteTrack":false})
    );
}

#[test]
fn provider_callback_from_a_different_origin_is_not_forwarded() {
    let mut metadata = tracker();
    metadata["id"] = json!(4);
    let host = FakeHost::configured().graphql(
        &["query PlatformTracker("],
        json!({"data":{"tracker":metadata}}).to_string(),
    );
    let mut request = request(
        "tracker.oauth",
        ActionTarget::Row {
            page_id: "trackers".into(),
            row_id: "4".into(),
            params: BTreeMap::new(),
        },
    );
    request.inputs.insert(
        "callback".into(),
        InputValue::Secret {
            value: SecretValue::new("https://evil.test/tracker-oauth?code=synthetic".into()),
        },
    );
    assert!(actions::run(&host, request).is_err());
    assert_eq!(
        host.requests().len(),
        1,
        "only a fresh tracker read is allowed"
    );
}

#[test]
fn whole_entry_download_paginates_beyond_the_multi_selection_limit() {
    let states: Vec<Value> = (1..=201)
        .map(|id| {
            let mut state = chapter();
            state["id"] = json!(id);
            state
        })
        .collect();
    let first = json!({"data":{"chapters":{"totalCount":201,"pageInfo":{"hasNextPage":true,"endCursor":"next"},"nodes":&states[..200]}}});
    let second = json!({"data":{"chapters":{"totalCount":201,"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":&states[200..]}}});
    let queue: Vec<Value> = (1..=201).map(|id| json!({"chapter":{"id":id}})).collect();
    let host=host()
        .graphql(&["query PlatformDownloads"],json!({"data":{"downloadStatus":{"state":"STOPPED","queue":[]}}}).to_string())
        .graphql(&["query PlatformChapters(","\"after\":null"],first.to_string())
        .graphql(&["query PlatformChapters(","\"after\":\"next\""],second.to_string())
        .graphql(&["mutation PlatformEnqueue"],json!({"data":{"enqueueChapterDownloads":{"downloadStatus":{"state":"STOPPED","queue":queue}}}}).to_string());
    let result = actions::run(
        &host,
        request("download.enqueue", ActionTarget::Entry { entry: entry() }),
    )
    .unwrap();
    assert_eq!(result.outcome, ActionOutcome::Started);
    assert_eq!(
        host.requests().len(),
        5,
        "one queue read, owner check, two chapter pages, one write"
    );
    let write = host.graphql_bodies().pop().unwrap();
    assert_eq!(
        write["variables"]["input"]["ids"].as_array().unwrap().len(),
        201
    );
}

#[test]
fn explicit_download_cleanup_does_not_mistake_an_incomplete_flag_for_file_absence() {
    let host=host()
        .graphql(&["query PlatformDownloads"],json!({"data":{"downloadStatus":{"state":"STOPPED","queue":[]}}}).to_string())
        .graphql(&["mutation PlatformDeleteDownloads"],json!({"data":{"deleteDownloadedChapters":{"chapters":[{"id":5,"isDownloaded":false}]}}}).to_string());
    let target = ActionTarget::Chapter {
        entry: entry(),
        chapter: chapter_ref(),
    };
    assert_eq!(
        actions::run(&host, request("download.delete", target))
            .unwrap()
            .outcome,
        ActionOutcome::Done
    );
    assert!(
        host.operations()
            .iter()
            .any(|operation| operation == "mutation PlatformDeleteDownloads")
    );
}
