//! Yaşam döngüsü: grup commit hata izolasyonu, commit sonrası olaylar, çökme kurtarma, iki aşamalı GC.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use common::{Harness, T0, message, noise};
use rustlook_core::SystemEvent;
use rustlook_core::ids::{AccountId, FolderId};
use rustlook_core::model::{CommandState, FolderRole, NewFolder};
use std::io::Cursor;

#[tokio::test]
async fn failing_request_does_not_poison_its_batch() {
    let h = Harness::new().await;
    let account = h.account().await;
    let w = h.storage.writer().clone();

    let mut tasks = Vec::new();
    for i in 0..40 {
        let w = w.clone();
        // Her 5. istek var olmayan hesaba klasör eklemeye çalışır (FK ihlali).
        let owner = if i % 5 == 0 { AccountId::new() } else { account };
        tasks.push(tokio::spawn(async move {
            w.upsert_folder(NewFolder {
                id: FolderId::new(),
                account_id: owner,
                parent_id: None,
                remote_id: None,
                name: format!("K{i}"),
                role: FolderRole::Custom,
            })
            .await
        }));
    }
    let mut ok = 0;
    let mut failed = 0;
    for task in tasks {
        match task.await.unwrap() {
            Ok(()) => ok += 1,
            Err(_) => failed += 1,
        }
    }
    assert_eq!((ok, failed), (32, 8));
    assert_eq!(h.count("SELECT COUNT(*) FROM folders").await, 32);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn events_are_published_only_after_commit() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let mut events = h.events.subscribe();

    let ids = h.storage.writer().ingest_messages(account, inbox, vec![message(1, T0, "e@x")]).await.unwrap();
    let mut ingested = false;
    while let Ok(event) = events.try_recv() {
        if let SystemEvent::MessagesIngested { .. } = event {
            // Olay geldiğinde veri okuma havuzundan görünür olmalı.
            assert!(h.storage.read().message_summary(ids[0]).await.is_ok());
            ingested = true;
        }
    }
    assert!(ingested);

    // Başarısız işlem olay üretmez.
    let bad = h.storage.writer().ingest_messages(AccountId::new(), inbox, vec![message(2, T0, "bad@x")]).await;
    assert!(bad.is_err());
    assert!(events.try_recv().is_err());
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn recovery_releases_leases_and_temp_files() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let archive = h.folder(account, "Arşiv", FolderRole::Archive).await;
    let w = h.storage.writer();
    let msg = w.ingest_messages(account, inbox, vec![message(1, T0, "c@x")]).await.unwrap()[0];
    w.move_messages(vec![msg], archive).await.unwrap();
    let leased = w.lease_commands(account, "w", 1).await.unwrap();
    assert_eq!(leased.len(), 1);
    // Yarım kalmış bir geçici blob dosyası bırak.
    std::fs::write(h.dir.path().join("blobs").join("tmp").join("yarim.part"), b"x").unwrap();

    let h = h.reopen().await;
    assert_eq!(h.recovery.released_leases, 1);
    assert_eq!(h.recovery.removed_temp_files, 1);
    assert_eq!(h.storage.read().command_state(leased[0].id).await.unwrap(), CommandState::Pending);
    // Yerel durum korunur.
    assert_eq!(h.storage.read().message_summary(msg).await.unwrap().folder_id, archive);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn gc_is_two_phase_and_spares_referenced_blobs() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let kept = h.storage.store_blob(Cursor::new(noise(10_000, 1))).await.unwrap();
    let orphan = h.storage.store_blob(Cursor::new(noise(10_000, 2))).await.unwrap();
    let mut msg = message(1, T0, "g@x");
    msg.raw_blob = Some(kept.hash);
    h.storage.writer().ingest_messages(account, inbox, vec![msg]).await.unwrap();

    let first = h.storage.collect_garbage(100).await.unwrap();
    assert!(first.deleted.is_empty(), "ilk turda yalnızca işaretlenir");
    assert_eq!(first.newly_marked, 1);

    let second = h.storage.collect_garbage(100).await.unwrap();
    assert_eq!(second.deleted, vec![orphan.hash]);
    assert!(!h.storage.blobs().contains(&orphan.hash).await.unwrap());
    assert!(h.storage.blobs().contains(&kept.hash).await.unwrap());
    assert_eq!(h.count("SELECT COUNT(*) FROM blobs").await, 1);
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn re_referenced_orphan_is_revived() {
    let h = Harness::new().await;
    let account = h.account().await;
    let inbox = h.folder(account, "INBOX", FolderRole::Inbox).await;
    let blob = h.storage.store_blob(Cursor::new(noise(5_000, 3))).await.unwrap();
    assert_eq!(h.storage.collect_garbage(100).await.unwrap().newly_marked, 1);

    let mut msg = message(1, T0, "rv@x");
    msg.body_text_blob = Some(blob.hash);
    h.storage.writer().ingest_messages(account, inbox, vec![msg]).await.unwrap();
    let report = h.storage.collect_garbage(100).await.unwrap();
    assert!(report.deleted.is_empty());
    assert!(h.storage.blobs().contains(&blob.hash).await.unwrap());
    h.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_is_idempotent_and_rejects_new_writes() {
    let h = Harness::new().await;
    h.storage.shutdown().await.unwrap();
    h.storage.shutdown().await.unwrap();
    let result = h.storage.writer().release_expired_leases().await;
    assert!(matches!(result, Err(rustlook_core::DomainError::Shutdown(_))));
}
