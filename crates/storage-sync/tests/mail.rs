//! E-posta alımı, konuşma birleştirme, sayfalama ve yerel bayrak/taşıma birleştirmesi.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use common::{Harness, T0, message};
use rustlook_core::model::{FlagChange, FolderRole};

#[tokio::test]
async fn ingest_is_idempotent_and_updates_in_place() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let w = h.storage.writer();

    let first = w.ingest_messages(account, inbox, vec![message(10, T0, "m1@x")]).await.unwrap();
    let mut changed = message(10, T0, "m1@x");
    changed.flags.read = true;
    let second = w.ingest_messages(account, inbox, vec![changed]).await.unwrap();

    assert_eq!(first, second, "aynı UID aynı yerel kimliğe eşlenmeli");
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 1);
    assert_eq!(h.storage.read().unread_count(inbox).await.unwrap(), 0);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn threading_handles_out_of_order_and_merges() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let w = h.storage.writer();
    let r = h.storage.read();

    // Yanıt, kökünden önce gelir.
    let mut reply = message(2, T0 + 10, "reply@x");
    reply.in_reply_to = Some("<root@x>".into());
    let reply_id = w.ingest_messages(account, inbox, vec![reply]).await.unwrap()[0];
    let root_id = w.ingest_messages(account, inbox, vec![message(1, T0, "root@x")]).await.unwrap()[0];
    assert_eq!(r.thread_of(reply_id).await.unwrap(), r.thread_of(root_id).await.unwrap());

    // Bağımsız ikinci konuşma, sonra ikisine birden atıf yapan e-posta → tek konuşma.
    let other_id = w.ingest_messages(account, inbox, vec![message(3, T0 + 20, "other@x")]).await.unwrap()[0];
    assert_ne!(r.thread_of(other_id).await.unwrap(), r.thread_of(root_id).await.unwrap());
    let mut bridge = message(4, T0 + 30, "bridge@x");
    bridge.references = vec!["<root@x>".into(), "<other@x>".into()];
    let bridge_id = w.ingest_messages(account, inbox, vec![bridge]).await.unwrap()[0];

    let thread = r.thread_of(bridge_id).await.unwrap();
    for id in [root_id, reply_id, other_id] {
        assert_eq!(r.thread_of(id).await.unwrap(), thread);
    }
    assert_eq!(h.count("SELECT COUNT(*) FROM threads").await, 1, "boş konuşmalar silinmeli");
    let stats = r.thread_stats(thread).await.unwrap();
    assert_eq!(stats.message_count, 4);
    assert_eq!(stats.unread_count, 4);
    assert_eq!(stats.last_message_at, T0 + 30);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn cursor_pagination_is_stable() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    // Aynı zamanlı e-postalar dahil: imleç (received_at, id) ile ayrışmalı.
    let batch: Vec<_> = (0..25u32).map(|i| message(i + 1, T0 + i64::from(i / 2), &format!("p{i}@x"))).collect();
    h.storage.writer().ingest_messages(account, inbox, batch).await.unwrap();

    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = h.storage.read().list_messages(inbox, cursor.as_ref(), 10).await.unwrap();
        seen.extend(page.items.iter().map(|m| (m.received_at, m.id)));
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(seen.len(), 25);
    let mut sorted = seen.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    sorted.dedup();
    assert_eq!(seen, sorted, "azalan sırada ve tekrarsız olmalı");
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn flag_changes_coalesce_and_cancel() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let w = h.storage.writer();
    let id = w.ingest_messages(account, inbox, vec![message(1, T0, "f@x")]).await.unwrap()[0];
    let read = FlagChange { read: Some(true), ..FlagChange::default() };
    let flag = FlagChange { flagged: Some(true), ..FlagChange::default() };

    w.set_flags(vec![id], read).await.unwrap();
    w.set_flags(vec![id], flag).await.unwrap();
    assert_eq!(h.count("SELECT COUNT(*) FROM sync_queue WHERE state = 'pending'").await, 1, "birleşmeli");
    let summary = h.storage.read().message_summary(id).await.unwrap();
    assert!(summary.flags.read && summary.flags.flagged && summary.has_pending_changes);

    // Sunucu eski bayraklarla tekrar gönderse de yerel (bekleyen) değişiklik korunur.
    w.ingest_messages(account, inbox, vec![message(1, T0, "f@x")]).await.unwrap();
    assert!(h.storage.read().message_summary(id).await.unwrap().flags.read);

    // Her şeyi geri al → komut iptal.
    w.set_flags(vec![id], FlagChange { read: Some(false), flagged: Some(false), ..FlagChange::default() })
        .await
        .unwrap();
    assert_eq!(h.count("SELECT COUNT(*) FROM sync_queue WHERE state = 'pending'").await, 0);
    assert_eq!(h.count("SELECT COUNT(*) FROM sync_queue WHERE state = 'cancelled'").await, 1);
    assert!(!h.storage.read().message_summary(id).await.unwrap().has_pending_changes);

    // Değişmeyen bayrak → işlem yok.
    let none = w.set_flags(vec![id], FlagChange { read: Some(false), ..FlagChange::default() }).await.unwrap();
    assert!(none.is_empty());
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn moves_coalesce_and_moving_back_cancels() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let archive = h.folder(account, "Arşiv", FolderRole::Archive).await;
    let trash = h.folder(account, "Çöp", FolderRole::Trash).await;
    let w = h.storage.writer();
    let id = w.ingest_messages(account, inbox, vec![message(7, T0, "mv@x")]).await.unwrap()[0];

    w.move_messages(vec![id], archive).await.unwrap();
    w.move_messages(vec![id], trash).await.unwrap();
    assert_eq!(h.count("SELECT COUNT(*) FROM sync_queue WHERE state = 'pending'").await, 1);
    assert_eq!(h.storage.read().message_summary(id).await.unwrap().folder_id, trash);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE remote_uid IS NULL").await, 1);

    w.move_messages(vec![id], inbox).await.unwrap();
    assert_eq!(h.count("SELECT COUNT(*) FROM sync_queue WHERE state = 'pending'").await, 0);
    assert_eq!(h.count("SELECT remote_uid FROM messages").await, 7, "UID geri yüklenmeli");
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn folder_cycles_are_rejected() {
    let h = Harness::new().await;
    let account = h.account().await;
    let a = h.folder(account, "A", FolderRole::Custom).await;
    let b = rustlook_core::ids::FolderId::new();
    let w = h.storage.writer();
    w.upsert_folder(rustlook_core::model::NewFolder {
        id: b,
        account_id: account,
        parent_id: Some(a),
        remote_id: None,
        name: "B".into(),
        role: FolderRole::Custom,
    })
    .await
    .unwrap();
    let cycle = w
        .upsert_folder(rustlook_core::model::NewFolder {
            id: a,
            account_id: account,
            parent_id: Some(b),
            remote_id: None,
            name: "A".into(),
            role: FolderRole::Custom,
        })
        .await;
    assert!(cycle.is_err());
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn threads_merged_within_one_batch_do_not_fail_the_batch() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let w = h.storage.writer();
    let r = h.storage.read();

    // Aynı partide iki ayrı konuşma ve ikisine birden atıf yapan yanıt:
    // ikinci konuşma birleştirilip silinir; parti yine de yazılmalı.
    let mut bridge = message(3, T0 + 20, "bridge@x");
    bridge.references = vec!["<a@x>".into(), "<b@x>".into()];
    let ids = w
        .ingest_messages(account, inbox, vec![message(1, T0, "a@x"), message(2, T0 + 10, "b@x"), bridge])
        .await
        .unwrap();
    let thread = r.thread_of(ids[2]).await.unwrap();
    for id in &ids {
        assert_eq!(r.thread_of(*id).await.unwrap(), thread);
    }
    assert_eq!(h.count("SELECT COUNT(*) FROM threads").await, 1);
    assert_eq!(r.thread_stats(thread).await.unwrap().message_count, 3);
    h.storage.shutdown().await.unwrap();
}
