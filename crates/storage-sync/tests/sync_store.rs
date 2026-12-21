//! `MailSyncStore` cephesi: klasör durumu, UIDVALIDITY sıfırlaması, uzak bayraklar,
//! silinen UID'ler ve taşınan e-postanın Message-ID ile tekilleştirilmesi.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use common::{Harness, T0, message};
use rustlook_core::model::{FlagChange, FolderRole, FolderSyncState, MessageFlags, RemoteFlagUpdate};
use rustlook_core::ports::MailSyncStore;
use tokio::io::AsyncReadExt;

#[tokio::test]
async fn folder_state_roundtrips_and_reset_clears_uids() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let store: &dyn MailSyncStore = &h.storage;

    let state = FolderSyncState {
        uid_validity: Some(7),
        uid_next: Some(12),
        highest_modseq: Some(900),
        last_synced_at: Some(T0),
    };
    store.save_folder_state(inbox, state).await.unwrap();
    let folders = store.sync_folders(account).await.unwrap();
    let synced = folders.iter().find(|f| f.id == inbox).unwrap();
    assert_eq!(synced.state, state);
    assert!(synced.sync_enabled);

    store
        .ingest_messages(account, inbox, vec![message(10, T0, "a@x"), message(11, T0 + 1, "b@x")])
        .await
        .unwrap();
    assert_eq!(store.known_uids(inbox).await.unwrap(), vec![10, 11]);

    assert_eq!(store.reset_folder(inbox).await.unwrap(), 2);
    assert!(store.known_uids(inbox).await.unwrap().is_empty());
    assert_eq!(h.count("SELECT COUNT(*) FROM threads").await, 0, "boş konuşmalar silinmeli");
    let after = store.sync_folders(account).await.unwrap();
    let synced = after.iter().find(|f| f.id == inbox).unwrap();
    assert_eq!(synced.state.uid_validity, None);
    assert_eq!(synced.state.highest_modseq, None);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn remote_flags_respect_pending_local_changes() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let store: &dyn MailSyncStore = &h.storage;
    let ids = store
        .ingest_messages(account, inbox, vec![message(1, T0, "a@x"), message(2, T0 + 1, "b@x")])
        .await
        .unwrap();

    // 2 numaralı e-postada yerel bekleyen değişiklik var: sunucu onu ezmemeli.
    h.storage
        .writer()
        .set_flags(vec![ids[1]], FlagChange { flagged: Some(true), ..FlagChange::default() })
        .await
        .unwrap();

    let seen = MessageFlags { read: true, ..MessageFlags::default() };
    let updates = vec![
        RemoteFlagUpdate { uid: 1, flags: seen, modseq: Some(50) },
        RemoteFlagUpdate { uid: 2, flags: seen, modseq: Some(51) },
        RemoteFlagUpdate { uid: 99, flags: seen, modseq: Some(52) },
    ];
    assert_eq!(store.apply_remote_flags(inbox, updates.clone()).await.unwrap(), 1);
    // Aynı değişiklik ikinci kez hiçbir şeyi değiştirmez.
    assert_eq!(store.apply_remote_flags(inbox, updates).await.unwrap(), 0);

    let first = h.storage.read().message_summary(ids[0]).await.unwrap();
    let second = h.storage.read().message_summary(ids[1]).await.unwrap();
    assert!(first.flags.read);
    assert!(!second.flags.read, "bekleyen yerel komut varken sunucu bayrağı uygulanmaz");
    assert!(second.flags.flagged);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn vanished_uids_are_removed_and_their_commands_cancelled() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let store: &dyn MailSyncStore = &h.storage;
    let ids = store
        .ingest_messages(account, inbox, vec![message(1, T0, "a@x"), message(2, T0 + 1, "b@x")])
        .await
        .unwrap();
    h.storage
        .writer()
        .set_flags(vec![ids[0]], FlagChange { read: Some(true), ..FlagChange::default() })
        .await
        .unwrap();

    assert_eq!(store.remove_remote_messages(inbox, vec![1, 77]).await.unwrap(), 1);
    assert_eq!(store.known_uids(inbox).await.unwrap(), vec![2]);
    assert_eq!(
        h.count("SELECT COUNT(*) FROM sync_queue WHERE state = 'cancelled'").await,
        1,
        "silinen e-postanın bekleyen komutu iptal edilmeli"
    );
    assert_eq!(store.remove_remote_messages(inbox, Vec::new()).await.unwrap(), 0);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn moved_message_is_deduplicated_by_message_id() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let archive = h.folder(account, "Archive", FolderRole::Archive).await;
    let store: &dyn MailSyncStore = &h.storage;
    let id = store.ingest_messages(account, inbox, vec![message(5, T0, "moved@x")]).await.unwrap()[0];

    // Kullanıcı taşıdı; MOVE komutu henüz sonuçlanmadan hedef klasör senkronize oldu.
    h.storage.writer().move_messages(vec![id], archive).await.unwrap();
    let location = store.remote_location(id).await.unwrap();
    assert_eq!(location.folder_id, archive);
    assert_eq!(location.remote_uid, None);

    let arrived = store.ingest_messages(account, archive, vec![message(301, T0, "moved@x")]).await.unwrap();
    assert_eq!(arrived, vec![id], "yeni UID mevcut e-postaya bağlanmalı, kopya oluşmamalı");
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 1);
    assert_eq!(store.remote_location(id).await.unwrap().remote_uid, Some(301));
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn blobs_roundtrip_through_the_port() {
    let h = Harness::new().await;
    let store: &dyn MailSyncStore = &h.storage;
    let data = common::noise(200_000, 3);
    let blob = store.store_blob(Box::pin(std::io::Cursor::new(data.clone()))).await.unwrap();
    let mut reader = store.open_blob(blob.hash).await.unwrap();
    let mut back = Vec::new();
    reader.read_to_end(&mut back).await.unwrap();
    assert_eq!(back, data);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn lease_can_be_filtered_by_operation() {
    use rustlook_core::model::{NewCommand, OpKind, TargetKind};
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let store: &dyn MailSyncStore = &h.storage;
    let ids = store.ingest_messages(account, inbox, vec![message(1, T0, "a@x")]).await.unwrap();
    h.storage
        .writer()
        .set_flags(vec![ids[0]], FlagChange { read: Some(true), ..FlagChange::default() })
        .await
        .unwrap();
    h.storage
        .writer()
        .enqueue_command(NewCommand {
            account_id: account,
            op_kind: OpKind::Send,
            target_kind: TargetKind::Message,
            target_id: rustlook_core::ids::MessageId::new().as_uuid(),
            payload: serde_json::json!({}),
            rollback: None,
            idempotency_key: None,
            coalesce_key: None,
            depends_on: None,
            base_revision: None,
        })
        .await
        .unwrap();
    let smtp = store.lease_commands(account, "smtp", 10, &[OpKind::Send]).await.unwrap();
    assert_eq!(smtp.len(), 1);
    assert_eq!(smtp[0].op_kind, OpKind::Send);
    let imap = store.lease_commands(account, "imap", 10, &[OpKind::SetFlags, OpKind::Move]).await.unwrap();
    assert_eq!(imap.len(), 1);
    assert_eq!(imap[0].op_kind, OpKind::SetFlags);
    h.storage.shutdown().await.unwrap();
}
