//! Graph istemcisi ve senkronizasyonu: `wiremock` sunucusu + gerçek (şifreli) depo.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use super::api::{DeltaNext, GraphApi};
use super::client::GraphClient;
use super::engine::GraphEngine;
use super::sync::{GraphSyncOptions, GraphSynchronizer};
use crate::auth::AccessTokenSource;
use crate::cloud::{CLOUD_OPS, execute};
use crate::test_support::{Harness, connector_with_roots, sample_message};
use base64::Engine as _;
use rustlook_core::model::{
    CommandResult, FlagChange, FolderRole, MessageFlags, NewCommand, OpKind, SendPayload, TargetKind,
};
use rustlook_core::secret::Secret;
use rustlook_core::{DomainError, DomainResult};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

#[derive(Default)]
struct CountingToken {
    invalidated: AtomicU32,
}

#[async_trait::async_trait]
impl AccessTokenSource for CountingToken {
    async fn access_token(&self) -> DomainResult<Secret> {
        let generation = self.invalidated.load(Ordering::SeqCst);
        Ok(Secret::from_text(&format!("token-{generation}")))
    }

    async fn invalidate(&self) {
        self.invalidated.fetch_add(1, Ordering::SeqCst);
    }
}

fn client(server: &MockServer, tokens: Arc<CountingToken>) -> GraphClient {
    let http = crate::net::http_client(connector_with_roots(Vec::new()).config()).unwrap();
    GraphClient::new(http, &format!("{}/v1.0", server.uri()), tokens).unwrap()
}

async fn mount_tree(server: &MockServer) {
    let uri = server.uri();
    Mock::given(method("GET"))
        .and(path("/v1.0/me/mailFolders/delta"))
        .and(wiremock::matchers::header_exists("Prefer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": [
                { "id": "child", "displayName": "Projeler", "parentFolderId": "inbox-id" },
                { "id": "inbox-id", "displayName": "Inbox", "parentFolderId": "root" },
                { "id": "sent-id", "displayName": "Sent Items", "parentFolderId": "root" }
            ],
            "@odata.deltaLink": format!("{uri}/v1.0/me/mailFolders/delta?$deltatoken=T1")
        })))
        .mount(server)
        .await;
    for (name, id) in [("inbox", "inbox-id"), ("sentitems", "sent-id")] {
        Mock::given(method("GET"))
            .and(path(format!("/v1.0/me/mailFolders/{name}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": id })))
            .mount(server)
            .await;
    }
    // Diğer bilinen klasörler bu posta kutusunda yok.
    Mock::given(method("GET"))
        .and(wiremock::matchers::path_regex(r"^/v1\.0/me/mailFolders/(drafts|deleteditems|junkemail|archive|outbox)$"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({ "error": { "code": "ErrorFolderNotFound" } })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn delta_sync_downloads_mime_then_applies_changes_and_removals() {
    let server = MockServer::start().await;
    let uri = server.uri();
    mount_tree(&server).await;
    // İlk tur: iki sayfa, iki yeni ileti.
    Mock::given(method("GET"))
        .and(path("/v1.0/me/mailFolders/inbox-id/messages/delta"))
        .and(query_param("$select", "id,isRead,isDraft,flag,receivedDateTime"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": [{ "id": "m1", "isRead": true, "isDraft": false, "flag": { "flagStatus": "notFlagged" },
                        "receivedDateTime": "2026-12-01T10:00:00Z" }],
            "@odata.nextLink": format!("{uri}/v1.0/me/mailFolders/inbox-id/messages/delta?$skiptoken=S1")
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/me/mailFolders/inbox-id/messages/delta"))
        .and(query_param("$skiptoken", "S1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": [{ "id": "m2", "isRead": false, "flag": { "flagStatus": "flagged" },
                        "receivedDateTime": "2026-12-02T10:00:00Z" }],
            "@odata.deltaLink": format!("{uri}/v1.0/me/mailFolders/inbox-id/messages/delta?$deltatoken=D1")
        })))
        .mount(&server)
        .await;
    for id in ["m1", "m2"] {
        Mock::given(method("GET"))
            .and(path(format!("/v1.0/me/messages/{id}/$value")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(sample_message(&format!("{id}@x"), "Graph")))
            .expect(1)
            .mount(&server)
            .await;
    }
    // İkinci tur: m1 okunmadı yapıldı, m2 silindi.
    Mock::given(method("GET"))
        .and(path("/v1.0/me/mailFolders/inbox-id/messages/delta"))
        .and(query_param("$deltatoken", "D1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": [
                { "id": "m1", "isRead": false, "flag": { "flagStatus": "notFlagged" } },
                { "id": "m2", "@removed": { "reason": "deleted" } }
            ],
            "@odata.deltaLink": format!("{uri}/v1.0/me/mailFolders/inbox-id/messages/delta?$deltatoken=D2")
        })))
        .mount(&server)
        .await;

    let h = Harness::new().await;
    let api = client(&server, Arc::default());
    let sync = GraphSynchronizer::new(h.store(), h.clock.clone(), h.account, GraphSyncOptions::default());
    let folders = sync.sync_folder_tree(&api).await.unwrap();
    assert_eq!(folders.len(), 3);
    let inbox = folders.iter().find(|f| f.role == FolderRole::Inbox).unwrap().clone();
    assert!(folders.iter().any(|f| f.role == FolderRole::Sent));
    assert_eq!(h.count("SELECT COUNT(*) FROM folders c JOIN folders p ON c.parent_id = p.id WHERE c.name = 'Projeler' AND p.remote_id = 'inbox-id'").await, 1,
        "alt klasör, sayfada üstünden önce gelse de üstüne bağlanmalı");

    let report = sync.sync_folder(&api, &inbox, &CancellationToken::new()).await.unwrap();
    assert_eq!((report.pages, report.downloaded), (2, 2));
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE remote_id IN ('m1', 'm2') AND raw_blob_hash IS NOT NULL").await, 2);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE remote_id = 'm2' AND is_flagged = 1 AND is_read = 0").await, 1);

    let report = sync.sync_folder(&api, &inbox, &CancellationToken::new()).await.unwrap();
    assert_eq!((report.downloaded, report.updated, report.removed), (0, 1, 1));
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 1);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE remote_id = 'm1' AND is_read = 0").await, 1);
    assert_eq!(h.count("SELECT COUNT(*) FROM sync_cursors WHERE cursor LIKE '%deltatoken=D2'").await, 1);
}

#[tokio::test]
async fn expired_delta_link_restarts_round() {
    let server = MockServer::start().await;
    let uri = server.uri();
    Mock::given(method("GET"))
        .and(query_param("$deltatoken", "OLD"))
        .respond_with(ResponseTemplate::new(410).set_body_json(json!({ "error": { "code": "SyncStateNotFound" } })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/me/mailFolders/f/messages/delta"))
        .and(query_param("$select", "id,isRead,isDraft,flag,receivedDateTime"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": [], "@odata.deltaLink": format!("{uri}/v1.0/me/mailFolders/f/messages/delta?$deltatoken=NEW")
        })))
        .expect(1)
        .mount(&server)
        .await;
    let h = Harness::new().await;
    let store = h.store();
    let folder = rustlook_core::model::SyncFolder {
        id: rustlook_core::ids::FolderId::new(),
        remote_id: Some("f".into()),
        name: "F".into(),
        role: FolderRole::Custom,
        sync_enabled: true,
        state: rustlook_core::model::FolderSyncState::default(),
    };
    store
        .upsert_folder(rustlook_core::model::NewFolder {
            id: folder.id,
            account_id: h.account,
            parent_id: None,
            remote_id: Some("f".into()),
            name: "F".into(),
            role: FolderRole::Custom,
        })
        .await
        .unwrap();
    store
        .save_sync_cursor(
            h.account,
            rustlook_core::model::CursorKind::Folder,
            folder.id.as_uuid(),
            Some(format!("{uri}/v1.0/me/mailFolders/f/messages/delta?$deltatoken=OLD")),
        )
        .await
        .unwrap();
    let sync = GraphSynchronizer::new(store, h.clock.clone(), h.account, GraphSyncOptions::default());
    sync.sync_folder(&client(&server, Arc::default()), &folder, &CancellationToken::new()).await.unwrap();
    assert_eq!(h.count("SELECT COUNT(*) FROM sync_cursors WHERE cursor LIKE '%deltatoken=NEW'").await, 1);
}

#[tokio::test]
async fn client_retries_401_and_429_and_refuses_foreign_links() {
    let server = MockServer::start().await;
    let calls = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&calls);
    Mock::given(method("GET"))
        .and(path("/v1.0/me/mailFolders/delta"))
        .respond_with(move |request: &Request| {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let auth = request.headers.get("authorization").unwrap().to_str().unwrap().to_owned();
            match n {
                0 => ResponseTemplate::new(401),
                1 => {
                    assert_eq!(auth, "Bearer token-1", "401 sonrası yenilenmiş token kullanılmalı");
                    ResponseTemplate::new(429).insert_header("Retry-After", "0")
                }
                _ => ResponseTemplate::new(200).set_body_json(json!({
                    "value": [], "@odata.deltaLink": "https://evil.example.com/steal?$deltatoken=X"
                })),
            }
        })
        .mount(&server)
        .await;
    let tokens = Arc::new(CountingToken::default());
    let api = client(&server, Arc::clone(&tokens));
    let page = api.folder_delta(None).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(tokens.invalidated.load(Ordering::SeqCst), 1);
    let DeltaNext::Done(link) = page.next else { panic!("tur bitmeliydi") };
    let followed = api.folder_delta(Some(&link)).await;
    assert!(matches!(followed, Err(DomainError::Integrity(_))), "başka sunucuya token gönderilmemeli");
    assert!(GraphClient::new(reqwest::Client::new(), "http://graph.example.com/v1.0/", Arc::new(CountingToken::default())).is_err());
}

#[tokio::test]
async fn commands_patch_flags_move_and_send_base64_mime() {
    let server = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path("/v1.0/me/messages/g1"))
        .and(body_json(json!({ "isRead": true, "flag": { "flagStatus": "flagged" } })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "g1" })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1.0/me/messages/g1/move"))
        .and(body_json(json!({ "destinationId": "archive-id" })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": "g1" })))
        .expect(1)
        .mount(&server)
        .await;
    let raw = sample_message("giden@x", "Graph gönderim");
    let expected = base64::engine::general_purpose::STANDARD.encode(&raw);
    Mock::given(method("POST"))
        .and(path("/v1.0/me/sendMail"))
        .and(header("content-type", "text/plain"))
        .and(wiremock::matchers::body_string(expected))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&server)
        .await;

    let h = Harness::new().await;
    let store = h.store();
    let inbox = rustlook_core::ids::FolderId::new();
    let archive = rustlook_core::ids::FolderId::new();
    for (id, remote, role) in [(inbox, "inbox-id", FolderRole::Inbox), (archive, "archive-id", FolderRole::Archive)] {
        store
            .upsert_folder(rustlook_core::model::NewFolder {
                id,
                account_id: h.account,
                parent_id: None,
                remote_id: Some(remote.into()),
                name: remote.into(),
                role,
            })
            .await
            .unwrap();
    }
    let mut message = crate::ingest::ingest_full(
        &store,
        Box::pin(std::io::Cursor::new(raw.clone())),
        crate::ingest::RemoteMeta { uid: 0, flags: MessageFlags::default(), modseq: None, received_at: None, size: 0 },
        &parser_engine::ParseLimits::default(),
        crate::test_support::T0,
    )
    .await
    .unwrap();
    message.remote_uid = None;
    message.remote_id = Some("g1".into());
    let blob = message.raw_blob.unwrap();
    let ids = store.ingest_messages(h.account, inbox, vec![message]).await.unwrap();
    h.storage.writer().set_flags(ids.clone(), FlagChange { read: Some(true), flagged: Some(true), ..FlagChange::default() }).await.unwrap();
    h.storage.writer().move_messages(ids.clone(), archive).await.unwrap();
    let size = raw.len() as u64;
    h.storage
        .writer()
        .enqueue_command(NewCommand {
            account_id: h.account,
            op_kind: OpKind::Send,
            target_kind: TargetKind::Message,
            target_id: rustlook_core::ids::MessageId::new().as_uuid(),
            payload: serde_json::to_value(SendPayload {
                raw_blob: blob,
                size_bytes: size,
                envelope_from: "test@example.com".into(),
                recipients: vec!["to@example.com".into()],
                dsn: None,
                sent_folder: None,
                append_to_server: false,
                bcc: Vec::new(),
            })
            .unwrap(),
            rollback: None,
            idempotency_key: None,
            coalesce_key: None,
            depends_on: None,
            base_revision: None,
        })
        .await
        .unwrap();

    let api: Arc<dyn GraphApi> = Arc::new(client(&server, Arc::default()));
    let engine = GraphEngine::new(Arc::clone(&api), GraphSynchronizer::new(Arc::clone(&store), h.clock.clone(), h.account, GraphSyncOptions::default()));
    let folders: HashMap<_, _> = store.sync_folders(h.account).await.unwrap().into_iter().map(|f| (f.id, f)).collect();
    // Taşıma, aynı iletinin bayrak komutuna bağımlıdır: kuyruk boşalana kadar kirala.
    let mut executed = 0;
    loop {
        let leased = store.lease_commands(h.account, "graph", 10, CLOUD_OPS).await.unwrap();
        if leased.is_empty() {
            break;
        }
        for command in leased {
            let execution = execute(&engine, store.as_ref(), &folders, &command).await;
            assert_eq!(execution.result, CommandResult::Succeeded { new_remote_uid: None, new_remote_id: None }, "{:?}", command.op_kind);
            store.complete_command(command.id, "graph", execution.result).await.unwrap();
            executed += 1;
        }
    }
    assert_eq!(executed, 3);

    // 3 MB'ı aşan ileti Graph ile gönderilmez (kalıcı hata, açık mesaj).
    let big = api.send_mime(Box::pin(std::io::Cursor::new(Vec::new())), super::MAX_MIME_SEND + 1).await;
    assert!(matches!(big, Err(DomainError::Validation(_))));
}

#[tokio::test]
async fn get_schedule_returns_busy_windows_in_utc() {
    use crate::availability::{AvailabilityService, BusyStatus};
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1.0/me/calendar/getSchedule"))
        .and(header("Prefer", "outlook.timezone=\"UTC\""))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": [
                { "scheduleId": "b@x.com", "error": { "message": "izin yok" } },
                { "scheduleId": "a@x.com", "scheduleItems": [
                    { "status": "busy", "start": { "dateTime": "2026-12-15T09:00:00.0000000", "timeZone": "UTC" },
                      "end": { "dateTime": "2026-12-15T10:00:00.0000000", "timeZone": "UTC" } },
                    { "status": "free", "start": { "dateTime": "2026-12-15T11:00:00.0000000", "timeZone": "UTC" },
                      "end": { "dateTime": "2026-12-15T12:00:00.0000000", "timeZone": "UTC" } }
                ] }
            ]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let api = client(&server, Arc::default());
    let result = api.availability(&["a@x.com".into(), "b@x.com".into()], 1_797_292_800_000, 1_797_379_200_000).await.unwrap();
    assert_eq!(result[0].address, "a@x.com");
    assert_eq!(result[0].busy.len(), 1);
    assert_eq!((result[0].busy[0].start_ms, result[0].busy[0].status), (1_797_325_200_000, BusyStatus::Busy));
    assert_eq!(result[1].error.as_deref(), Some("izin yok"));
}
