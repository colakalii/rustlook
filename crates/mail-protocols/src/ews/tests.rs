//! EWS istemcisi ve senkronizasyonu: `wiremock` SOAP sunucusu + gerçek (şifreli) depo.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use super::api::EwsApi;
use super::client::{EwsAuth, EwsClient};
use super::engine::EwsEngine;
use super::sync::{EwsSyncOptions, EwsSynchronizer};
use crate::cloud::{CLOUD_OPS, execute};
use crate::test_support::{Harness, connector_with_roots, sample_message};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rustlook_core::DomainError;
use rustlook_core::model::{CommandResult, FlagChange, FolderRole, MessageFlags, NewCommand, NewFolder, OpKind, SendPayload, TargetKind};
use rustlook_core::secret::Secret;
use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{body_string_contains, header, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

const M: &str = "xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" \
                 xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"";

fn soap(body: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\">\
         <s:Body>{body}</s:Body></s:Envelope>"
    )
}

fn ok(kind: &str, inner: &str) -> String {
    soap(&format!(
        "<m:{kind}Response {M}><m:ResponseMessages><m:{kind}ResponseMessage ResponseClass=\"Success\">\
         <m:ResponseCode>NoError</m:ResponseCode>{inner}</m:{kind}ResponseMessage></m:ResponseMessages></m:{kind}Response>"
    ))
}

fn error(kind: &str, code: &str) -> String {
    soap(&format!(
        "<m:{kind}Response {M}><m:ResponseMessages><m:{kind}ResponseMessage ResponseClass=\"Error\">\
         <m:MessageText>hata</m:MessageText><m:ResponseCode>{code}</m:ResponseCode>\
         </m:{kind}ResponseMessage></m:ResponseMessages></m:{kind}Response>"
    ))
}

fn xml(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.into_bytes(), "text/xml; charset=utf-8")
}

fn client(server: &MockServer) -> EwsClient {
    let http = crate::net::http_client(connector_with_roots(Vec::new()).config()).unwrap();
    let auth = EwsAuth::Basic {
        username: "KURUM\\deniz".into(),
        password: Secret::from_text("gizli"),
    };
    EwsClient::new(http, &format!("{}/EWS/Exchange.asmx", server.uri()), auth).unwrap()
}

fn item(id: &str, read: bool, flagged: bool) -> String {
    let status = if flagged { "Flagged" } else { "NotFlagged" };
    format!(
        "<t:Message><t:ItemId Id=\"{id}\" ChangeKey=\"ck\"/><t:DateTimeReceived>2026-12-01T10:00:00Z</t:DateTimeReceived>\
         <t:IsDraft>false</t:IsDraft><t:Flag><t:FlagStatus>{status}</t:FlagStatus></t:Flag><t:IsRead>{read}</t:IsRead></t:Message>"
    )
}

async fn mount_tree(server: &MockServer) {
    // GetFolder: yanıtlar istek sırasıyla (inbox, sentitems, drafts, deleteditems, junkemail, outbox, archive).
    let mut messages = String::new();
    for (i, id) in ["inbox-id", "sent-id"].iter().enumerate() {
        let _ = i;
        messages.push_str(&format!(
            "<m:GetFolderResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode>\
             <m:Folders><t:Folder><t:FolderId Id=\"{id}\"/></t:Folder></m:Folders></m:GetFolderResponseMessage>"
        ));
    }
    for _ in 0..5 {
        messages.push_str(
            "<m:GetFolderResponseMessage ResponseClass=\"Error\"><m:ResponseCode>ErrorFolderNotFound</m:ResponseCode>\
             </m:GetFolderResponseMessage>",
        );
    }
    Mock::given(method("POST"))
        .and(body_string_contains("<m:GetFolder>"))
        .respond_with(xml(soap(&format!("<m:GetFolderResponse {M}><m:ResponseMessages>{messages}</m:ResponseMessages></m:GetFolderResponse>"))))
        .mount(server)
        .await;
    let folder = |id: &str, parent: &str, name: &str, class: &str| {
        format!(
            "<t:Create><t:Folder><t:FolderId Id=\"{id}\"/><t:ParentFolderId Id=\"{parent}\"/>\
             <t:FolderClass>{class}</t:FolderClass><t:DisplayName>{name}</t:DisplayName></t:Folder></t:Create>"
        )
    };
    let changes = [
        folder("child", "inbox-id", "Projeler", "IPF.Note"),
        folder("inbox-id", "root", "Gelen Kutusu", "IPF.Note"),
        folder("sent-id", "root", "Gönderilmiş Öğeler", "IPF.Note"),
        "<t:Create><t:CalendarFolder><t:FolderId Id=\"cal\"/><t:ParentFolderId Id=\"root\"/>\
         <t:FolderClass>IPF.Appointment</t:FolderClass><t:DisplayName>Takvim</t:DisplayName></t:CalendarFolder></t:Create>"
            .to_owned(),
    ]
    .concat();
    Mock::given(method("POST"))
        .and(body_string_contains("<m:SyncFolderHierarchy>"))
        .respond_with(xml(ok(
            "SyncFolderHierarchy",
            &format!("<m:SyncState>H1</m:SyncState><m:IncludesLastFolderInRange>true</m:IncludesLastFolderInRange><m:Changes>{changes}</m:Changes>"),
        )))
        .mount(server)
        .await;
}

fn mime_response(raw: &[u8]) -> ResponseTemplate {
    // base64 satırlara bölünmüş gelir (sunucular 76 karakterde kırabilir).
    let encoded = BASE64.encode(raw);
    let wrapped: Vec<&str> = encoded.as_bytes().chunks(76).map(|c| std::str::from_utf8(c).unwrap()).collect();
    xml(ok(
        "GetItem",
        &format!("<m:Items><t:Message><t:MimeContent CharacterSet=\"UTF-8\">{}</t:MimeContent><t:ItemId Id=\"x\"/></t:Message></m:Items>", wrapped.join("\r\n")),
    ))
}

#[tokio::test]
async fn sync_streams_mime_follows_read_changes_and_removals() {
    let server = MockServer::start().await;
    mount_tree(&server).await;
    // Özel eşleşmeler önce bağlanır (ilk eşleşen kazanır).
    Mock::given(method("POST"))
        .and(body_string_contains("<m:SyncState>I2</m:SyncState>"))
        .respond_with(xml(ok(
            "SyncFolderItems",
            "<m:SyncState>I3</m:SyncState><m:IncludesLastItemInRange>true</m:IncludesLastItemInRange><m:Changes>\
             <t:ReadFlagChange><t:ItemId Id=\"e1\"/><t:IsRead>false</t:IsRead></t:ReadFlagChange>\
             <t:Delete><t:ItemId Id=\"e2\"/></t:Delete></m:Changes>",
        )))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_string_contains("<m:SyncState>I1</m:SyncState>"))
        .respond_with(xml(ok(
            "SyncFolderItems",
            &format!(
                "<m:SyncState>I2</m:SyncState><m:IncludesLastItemInRange>true</m:IncludesLastItemInRange>\
                 <m:Changes><t:Create>{}</t:Create><t:Create>{}</t:Create></m:Changes>",
                item("e2", false, true),
                item("e3", false, false)
            ),
        )))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_string_contains("<m:SyncFolderItems>"))
        .and(body_string_contains("inbox-id"))
        .respond_with(xml(ok(
            "SyncFolderItems",
            &format!(
                "<m:SyncState>I1</m:SyncState><m:IncludesLastItemInRange>false</m:IncludesLastItemInRange>\
                 <m:Changes><t:Create>{}</t:Create></m:Changes>",
                item("e1", true, true)
            ),
        )))
        .mount(&server)
        .await;
    for id in ["e1", "e2"] {
        Mock::given(method("POST"))
            .and(body_string_contains("IncludeMimeContent"))
            .and(body_string_contains(format!("Id=\"{id}\"")))
            .respond_with(mime_response(&sample_message(&format!("{id}@x"), "EWS")))
            .expect(1)
            .mount(&server)
            .await;
    }
    // e3 bu arada silindi: kalıcı hata, tur yine tamamlanır.
    Mock::given(method("POST"))
        .and(body_string_contains("IncludeMimeContent"))
        .and(body_string_contains("Id=\"e3\""))
        .respond_with(xml(error("GetItem", "ErrorItemNotFound")))
        .mount(&server)
        .await;
    // ReadFlagChange sonrası güncel durum: okunmadı, bayrak korunur.
    Mock::given(method("POST"))
        .and(body_string_contains("<m:GetItem>"))
        .and(body_string_contains("Id=\"e1\""))
        .respond_with(xml(ok("GetItem", &format!("<m:Items>{}</m:Items>", item("e1", false, true)))))
        .expect(1)
        .mount(&server)
        .await;

    let h = Harness::new().await;
    let api = client(&server);
    let sync = EwsSynchronizer::new(h.store(), h.clock.clone(), h.account, EwsSyncOptions::default());
    let folders = sync.sync_folder_tree(&api).await.unwrap();
    assert_eq!(folders.len(), 3, "takvim klasörü posta tarafına alınmamalı");
    assert_eq!(
        h.count("SELECT COUNT(*) FROM folders c JOIN folders p ON c.parent_id = p.id WHERE c.name = 'Projeler' AND p.remote_id = 'inbox-id'").await,
        1
    );
    let inbox = folders.iter().find(|f| f.role == FolderRole::Inbox).unwrap().clone();
    assert!(folders.iter().any(|f| f.role == FolderRole::Sent));

    let report = sync.sync_folder(&api, &inbox, &CancellationToken::new()).await.unwrap();
    assert_eq!((report.pages, report.downloaded, report.failed), (2, 2, 1));
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE remote_id IN ('e1', 'e2') AND raw_blob_hash IS NOT NULL").await, 2);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE subject = 'EWS'").await, 2, "MIME akıştan doğru çözülmeli");

    let report = sync.sync_folder(&api, &inbox, &CancellationToken::new()).await.unwrap();
    assert_eq!((report.downloaded, report.updated, report.removed), (0, 1, 1));
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 1);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE remote_id = 'e1' AND is_read = 0 AND is_flagged = 1").await, 1);
    assert_eq!(h.count("SELECT COUNT(*) FROM sync_cursors WHERE cursor = 'I3'").await, 1);
}

#[tokio::test]
async fn invalid_sync_state_restarts_and_auth_errors_are_classified() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_string_contains("<m:SyncState>OLD</m:SyncState>"))
        .respond_with(ResponseTemplate::new(500).set_body_raw(error("SyncFolderItems", "ErrorInvalidSyncStateData").into_bytes(), "text/xml"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_string_contains("<m:SyncFolderItems>"))
        .and(header("authorization", format!("Basic {}", BASE64.encode("KURUM\\deniz:gizli")).as_str()))
        .respond_with(xml(ok(
            "SyncFolderItems",
            "<m:SyncState>NEW</m:SyncState><m:IncludesLastItemInRange>true</m:IncludesLastItemInRange><m:Changes/>",
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_string_contains("<m:UpdateItem"))
        .respond_with(ResponseTemplate::new(401))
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
        .upsert_folder(NewFolder {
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
        .save_sync_cursor(h.account, rustlook_core::model::CursorKind::Folder, folder.id.as_uuid(), Some("OLD".into()))
        .await
        .unwrap();
    let api = client(&server);
    let sync = EwsSynchronizer::new(Arc::clone(&store), h.clock.clone(), h.account, EwsSyncOptions::default());
    let report = sync.sync_folder(&api, &folder, &CancellationToken::new()).await.unwrap();
    assert_eq!(report.pages, 1);
    assert_eq!(h.count("SELECT COUNT(*) FROM sync_cursors WHERE cursor = 'NEW'").await, 1);

    let denied = api.update_flags("x", &FlagChange { read: Some(true), ..FlagChange::default() }).await;
    assert!(matches!(denied, Err(DomainError::AuthRequired(_))));
    let http = reqwest::Client::new();
    let plain = EwsClient::new(http, "http://posta.example.com/EWS/Exchange.asmx", EwsAuth::Basic { username: "a".into(), password: Secret::from_text("b") });
    assert!(plain.is_err(), "parola düz HTTP üzerinden gönderilmemeli");
}

#[tokio::test]
async fn commands_update_move_and_send_and_save_copy() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_string_contains("<m:UpdateItem"))
        .and(body_string_contains("<t:IsRead>true</t:IsRead>"))
        .and(body_string_contains("<t:FlagStatus>Flagged</t:FlagStatus>"))
        .respond_with(xml(ok("UpdateItem", "<m:Items><t:Message><t:ItemId Id=\"e1\"/></t:Message></m:Items>")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_string_contains("<m:MoveItem"))
        .and(body_string_contains("<t:FolderId Id=\"archive-id\"/>"))
        .respond_with(xml(ok("MoveItem", "<m:Items><t:Message><t:ItemId Id=\"e1-tasindi\"/></t:Message></m:Items>")))
        .expect(1)
        .mount(&server)
        .await;
    let raw = sample_message("giden@x", "EWS gönderim");
    let mut with_bcc = b"Bcc: gizli@example.com\r\n".to_vec();
    with_bcc.extend_from_slice(&raw);
    Mock::given(method("POST"))
        .and(body_string_contains("MessageDisposition=\"SendAndSaveCopy\""))
        .and(body_string_contains("<t:DistinguishedFolderId Id=\"sentitems\"/>"))
        .and(body_string_contains(BASE64.encode(&with_bcc)))
        .respond_with(xml(ok("CreateItem", "<m:Items/>")))
        .expect(1)
        .mount(&server)
        .await;

    let h = Harness::new().await;
    let store = h.store();
    let inbox = rustlook_core::ids::FolderId::new();
    let archive = rustlook_core::ids::FolderId::new();
    for (id, remote, role) in [(inbox, "inbox-id", FolderRole::Inbox), (archive, "archive-id", FolderRole::Archive)] {
        store
            .upsert_folder(NewFolder {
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
    message.remote_id = Some("e1".into());
    let blob = message.raw_blob.unwrap();
    let ids = store.ingest_messages(h.account, inbox, vec![message]).await.unwrap();
    h.storage.writer().set_flags(ids.clone(), FlagChange { read: Some(true), flagged: Some(true), ..FlagChange::default() }).await.unwrap();
    h.storage.writer().move_messages(ids.clone(), archive).await.unwrap();
    h.storage
        .writer()
        .enqueue_command(NewCommand {
            account_id: h.account,
            op_kind: OpKind::Send,
            target_kind: TargetKind::Message,
            target_id: rustlook_core::ids::MessageId::new().as_uuid(),
            payload: serde_json::to_value(SendPayload {
                raw_blob: blob,
                size_bytes: raw.len() as u64,
                envelope_from: "test@example.com".into(),
                recipients: vec!["to@example.com".into(), "gizli@example.com".into()],
                dsn: None,
                sent_folder: None,
                append_to_server: false,
                bcc: vec!["gizli@example.com".into()],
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

    let api: Arc<dyn EwsApi> = Arc::new(client(&server));
    let engine = EwsEngine::new(Arc::clone(&api), EwsSynchronizer::new(Arc::clone(&store), h.clock.clone(), h.account, EwsSyncOptions::default()));
    let folders: HashMap<_, _> = store.sync_folders(h.account).await.unwrap().into_iter().map(|f| (f.id, f)).collect();
    let mut results = Vec::new();
    loop {
        let leased = store.lease_commands(h.account, "ews", 10, CLOUD_OPS).await.unwrap();
        if leased.is_empty() {
            break;
        }
        for command in leased {
            let execution = execute(&engine, store.as_ref(), &folders, &command).await;
            results.push((command.op_kind, execution.result.clone()));
            store.complete_command(command.id, "ews", execution.result).await.unwrap();
        }
    }
    assert_eq!(results.len(), 3);
    assert!(results.iter().any(|(op, r)| *op == OpKind::Move
        && *r == CommandResult::Succeeded { new_remote_uid: None, new_remote_id: Some("e1-tasindi".into()) }));
    assert!(results.iter().all(|(_, r)| matches!(r, CommandResult::Succeeded { .. })), "{results:?}");
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE remote_id = 'e1-tasindi'").await, 1, "taşımada değişen EWS kimliği kaydedilmeli");
}
