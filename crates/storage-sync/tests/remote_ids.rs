//! POP3 UIDL defteri, Graph/EWS metin kimlikleri, opak imleçler, kalıcılık
//! bariyeri ve gönderilen iletinin Gönderilmiş Öğeler'e alınması.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use common::{Harness, T0, message};
use rustlook_core::model::{
    AppendPayload, BlobHash, CommandResult, CursorKind, FolderRole, MessageFlags, NewCommand, NewMessage, OpKind,
    RemoteItemUpdate, SendPayload, TargetKind,
};
use rustlook_core::ports::MailSyncStore;

fn remote(id: &str, received_at: i64, message_id: &str) -> NewMessage {
    NewMessage {
        remote_uid: None,
        remote_id: Some(id.into()),
        ..message(0, received_at, message_id)
    }
}

#[tokio::test]
async fn pop3_ledger_survives_local_delete_and_dedupes() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "Gelen", FolderRole::Inbox).await;
    let store: &dyn MailSyncStore = &h.storage;

    let batch = vec![
        ("U1".to_string(), remote("pop3:U1", T0, "a@x")),
        ("U2".to_string(), remote("pop3:U2", T0 + 1, "b@x")),
    ];
    let ids = store.ingest_pop3(account, inbox, batch.clone()).await.unwrap();
    // Aynı parti ikinci kez (ör. DELE öncesi kopan bağlantı) yeni e-posta oluşturmaz.
    let again = store.ingest_pop3(account, inbox, batch).await.unwrap();
    assert_eq!(ids, again);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 2);

    let mut ledger = store.pop3_ledger(account).await.unwrap();
    ledger.sort_by(|a, b| a.uidl.cmp(&b.uidl));
    assert_eq!(ledger.len(), 2);
    assert!(ledger.iter().all(|s| s.message_present && s.first_seen_at == T0));

    // Kullanıcı kalıcı olarak sildi: UIDL defterde kalır, ileti bir daha inmez.
    assert_eq!(store.remove_remote_ids(inbox, vec!["pop3:U1".into()]).await.unwrap(), 1);
    let ledger = store.pop3_ledger(account).await.unwrap();
    let u1 = ledger.iter().find(|s| s.uidl == "U1").unwrap();
    assert!(!u1.message_present);

    assert_eq!(store.forget_pop3(account, vec!["U1".into(), "YOK".into()]).await.unwrap(), 1);
    assert_eq!(store.pop3_ledger(account).await.unwrap().len(), 1);

    let invalid = store
        .ingest_pop3(account, inbox, vec![("boşluk var".into(), remote("pop3:x", T0, "c@x"))])
        .await;
    assert!(invalid.is_err(), "RFC 1939 dışı UIDL reddedilmeli");
    store.make_durable().await.unwrap();
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn remote_items_follow_server_moves() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "Inbox", FolderRole::Inbox).await;
    let archive = h.folder(account, "Archive", FolderRole::Archive).await;
    let store: &dyn MailSyncStore = &h.storage;
    let ids = store.ingest_messages(account, inbox, vec![remote("g1", T0, "a@x")]).await.unwrap();

    let read = MessageFlags { read: true, flagged: true, ..MessageFlags::default() };
    let missing = store
        .apply_remote_items(
            account,
            archive,
            vec![
                RemoteItemUpdate { remote_id: "g1".into(), flags: read },
                RemoteItemUpdate { remote_id: "g2".into(), flags: read },
            ],
        )
        .await
        .unwrap();
    assert_eq!(missing, vec!["g2".to_string()]);
    let summary = h.storage.read().message_summary(ids[0]).await.unwrap();
    assert_eq!(summary.folder_id, archive, "sunucuda taşınan ileti yerelde de taşınmalı");
    assert!(summary.flags.read && summary.flags.flagged);

    // Eski klasörün delta'sı "@removed" bildirir: ileti artık orada değil, silinmez.
    assert_eq!(store.remove_remote_ids(inbox, vec!["g1".into()]).await.unwrap(), 0);
    assert_eq!(store.remove_remote_ids(archive, vec!["g1".into()]).await.unwrap(), 1);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn sync_cursor_roundtrip() {
    let h = Harness::new().await;
    let account = h.account().await;
    let store: &dyn MailSyncStore = &h.storage;
    let resource = account.as_uuid();
    assert_eq!(store.sync_cursor(account, CursorKind::FolderTree, resource).await.unwrap(), None);
    store
        .save_sync_cursor(account, CursorKind::FolderTree, resource, Some("delta-1".into()))
        .await
        .unwrap();
    store
        .save_sync_cursor(account, CursorKind::FolderTree, resource, Some("delta-2".into()))
        .await
        .unwrap();
    assert_eq!(
        store.sync_cursor(account, CursorKind::FolderTree, resource).await.unwrap().as_deref(),
        Some("delta-2")
    );
    assert_eq!(store.sync_cursor(account, CursorKind::Folder, resource).await.unwrap(), None);
    store.save_sync_cursor(account, CursorKind::FolderTree, resource, None).await.unwrap();
    assert_eq!(store.sync_cursor(account, CursorKind::FolderTree, resource).await.unwrap(), None);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn sent_message_moves_to_sent_and_queues_append() {
    let h = Harness::new().await;
    let account = h.account().await;
    let outbox = h.folder(account, "Giden", FolderRole::Outbox).await;
    let sent = h.folder(account, "Sent", FolderRole::Sent).await;
    let store: &dyn MailSyncStore = &h.storage;
    let local = NewMessage {
        remote_uid: None,
        ..message(0, T0, "giden@x")
    };
    let ids = store.ingest_messages(account, outbox, vec![local]).await.unwrap();
    let raw_blob = BlobHash::from_bytes([7; 32]);
    let payload = SendPayload {
        raw_blob,
        size_bytes: 1234,
        envelope_from: "test@example.com".into(),
        recipients: vec!["to@example.com".into()],
        dsn: None,
        sent_folder: Some(sent),
        append_to_server: true,
        bcc: Vec::new(),
    };
    h.storage
        .writer()
        .enqueue_command(NewCommand {
            account_id: account,
            op_kind: OpKind::Send,
            target_kind: TargetKind::Message,
            target_id: ids[0].as_uuid(),
            payload: serde_json::to_value(&payload).unwrap(),
            rollback: None,
            idempotency_key: None,
            coalesce_key: None,
            depends_on: None,
            base_revision: None,
        })
        .await
        .unwrap();
    let leased = store.lease_commands(account, "smtp", 5, &[OpKind::Send]).await.unwrap();
    assert_eq!(leased.len(), 1);
    store
        .complete_command(
            leased[0].id,
            "smtp",
            CommandResult::Succeeded {
                new_remote_uid: None,
                new_remote_id: None,
            },
        )
        .await
        .unwrap();

    let summary = h.storage.read().message_summary(ids[0]).await.unwrap();
    assert_eq!(summary.folder_id, sent);
    assert!(summary.flags.read);

    let appends = store.lease_commands(account, "imap", 5, &[OpKind::Append]).await.unwrap();
    assert_eq!(appends.len(), 1);
    assert_eq!(appends[0].target_id, ids[0].as_uuid());
    let append: AppendPayload = serde_json::from_value(appends[0].payload.clone()).unwrap();
    assert_eq!(append.folder_id, sent);
    assert_eq!(append.raw_blob, raw_blob);
    assert!(append.seen);

    // Sunucunun kendi kopyası (Graph/EWS kimliğiyle) gelirse yerel kopyaya bağlanır.
    let server_copy = remote("srv-1", T0 + 5, "giden@x");
    let linked = store.ingest_messages(account, sent, vec![server_copy]).await.unwrap();
    assert_eq!(linked, ids);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 1);
    h.storage.shutdown().await.unwrap();
}
