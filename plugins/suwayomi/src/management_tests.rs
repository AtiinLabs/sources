//! Management boundary fixtures: bounded pages, partial reads, destructive consent and jobs.

use crate::testing::{FakeHost, GRAPHQL};
use crate::{actions, management};
use ito_rs::actions::{ActionOutcome, ActionRequest, ActionTarget, InputValue};
use ito_rs::pages::PageRequest;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn request(id: &str, page: &str, row: Option<&str>) -> ActionRequest {
    let params = BTreeMap::new();
    ActionRequest {
        v: 1,
        now_ms: 0,
        target: if let Some(row) = row {
            ActionTarget::Row {
                page_id: page.into(),
                row_id: row.into(),
                params,
            }
        } else {
            ActionTarget::Page {
                page_id: page.into(),
                params,
            }
        },
        action_id: id.into(),
        inputs: BTreeMap::new(),
        confirmed: true,
        invocation_id: Some("fixture-invocation".into()),
        continuation: None,
    }
}
fn page(id: &str) -> PageRequest {
    PageRequest {
        v: 1,
        now_ms: 0,
        page_id: id.into(),
        params: BTreeMap::new(),
        cursor: None,
        query: None,
        filters: BTreeMap::new(),
        limit: 1,
    }
}
fn item(id: i32, position: i32) -> Value {
    json!({"position":position,"progress":0.5,"state":"DOWNLOADING","tries":0,"chapter":{"id":id,"name":"Synthetic chapter","isDownloaded":false,"mangaId":1},"manga":{"id":1,"sourceId":"0","url":"/synthetic","title":"Synthetic series"}})
}

#[test]
fn download_page_is_bounded_and_reports_real_queue_progress() {
    let host = FakeHost::configured().graphql(
        &["query PlatformDownloads"],
        json!({"data":{"downloadStatus":{"state":"STARTED","queue":[item(5,0),item(6,1)]}}})
            .to_string(),
    );
    let page = management::page(&host, &page("downloads")).unwrap();
    assert_eq!(page.next_cursor.as_deref(), Some("1"));
    assert_eq!(page.sections[0].rows.len(), 1);
    assert_eq!(
        page.sections[0].rows[0].progress.as_ref().unwrap().value,
        Some(0.5)
    );
}

#[test]
fn clear_queue_requires_consent_and_a_real_empty_queue_ack() {
    let host=FakeHost::configured().graphql(&["query PlatformDownloads"],json!({"data":{"downloadStatus":{"state":"STOPPED","queue":[item(5,0)]}}}).to_string()).graphql(&["mutation PlatformClear"],json!({"data":{"clearDownloader":{"downloadStatus":{"state":"STOPPED","queue":[item(5,0)]}}}}).to_string());
    let mut request = request("download.clear", "downloads", None);
    request.confirmed = false;
    assert!(actions::run(&host, request.clone()).is_err());
    assert_eq!(host.graphql_bodies().len(), 1);
    request.confirmed = true;
    assert!(
        actions::run(&host, request).is_err(),
        "HTTP 200 with an unchanged queue is not acknowledgment"
    );
}

#[test]
fn library_update_job_is_started_not_done() {
    let host=FakeHost::configured().graphql(&["query PlatformUpdateStatus"],json!({"data":{"libraryUpdateStatus":{"jobsInfo":{"isRunning":false}}}}).to_string()).graphql(&["mutation PlatformUpdateLibrary"],json!({"data":{"updateLibrary":{"updateStatus":{"jobsInfo":{"isRunning":false,"totalJobs":0,"finishedJobs":0}}}}}).to_string());
    assert_eq!(
        actions::run(&host, request("update.start", "updates", None))
            .unwrap()
            .outcome,
        ActionOutcome::Started
    );
}

#[test]
fn extension_install_is_confirmed_and_rejects_null_payload() {
    let host=FakeHost::configured().graphql(&["query PlatformExtension("],json!({"data":{"extension":{"pkgName":"synthetic.extension","isInstalled":false,"hasUpdate":false}}}).to_string()).graphql(&["mutation PlatformExtensionChange"],json!({"data":{"updateExtension":{"extension":null}}}).to_string());
    let mut request = request(
        "extension.install",
        "extensions",
        Some("synthetic.extension"),
    );
    request.confirmed = false;
    assert!(actions::run(&host, request.clone()).is_err());
    assert!(host.requests().is_empty());
    request.confirmed = true;
    assert!(actions::run(&host, request).is_err());
}

#[test]
fn store_urls_with_credentials_or_token_queries_are_not_dispatched() {
    let store_list=json!({"data":{"extensionStores":{"totalCount":0,"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}).to_string();
    for url in [
        "http://public.test/index.pb",
        "https://user:pass@store.test/index.pb",
        "https://store.test/index.pb?token=synthetic-secret",
    ] {
        let host = FakeHost::configured().graphql(&["query PlatformStores"], &store_list);
        let mut request = request("store.add", "stores", None);
        request
            .inputs
            .insert("url".into(), InputValue::Text { value: url.into() });
        assert!(actions::run(&host, request).is_err());
        assert_eq!(host.requests().len(), 1);
    }
}

#[test]
fn mutation_transport_failure_never_replays() {
    let host = FakeHost::configured()
        .graphql(
            &["query PlatformDownloads"],
            json!({"data":{"downloadStatus":{"state":"STOPPED","queue":[item(5,0)]}}}).to_string(),
        )
        .fail(
            crate::host::Method::Post,
            GRAPHQL,
            &["mutation PlatformClear"],
        );
    assert!(actions::run(&host, request("download.clear", "downloads", None)).is_err());
    assert_eq!(
        host.requests().len(),
        2,
        "fresh read then exactly one mutation"
    );
}
