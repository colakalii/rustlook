//! Senkronizasyon motoru, komut yürütme ve işçi testleri: bellek içi IMAP
//! sunucusu + gerçek (şifreli SQLite) depo.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use super::mock::Mock;
use super::session::{ImapCapabilities, ImapSession};
use super::sync::{ImapSynchronizer, SyncOptions};
use super::worker::{ImapWorker, WorkerSettings, WorkerStatus};
use crate::test_support::{Harness, sample_message, sample_message_with_body};
use rustlook_core::DomainError;
use rustlook_core::model::{FlagChange, FolderRole, MessageFlags, SyncFolder};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn synchronizer(h: &Harness, options: SyncOptions) -> ImapSynchronizer {
    ImapSynchronizer::new(h.store(), h.clock.clone(), h.account, options)
}

async fn folder(h: &Harness, role: FolderRole) -> SyncFolder {
    h.store()
        .sync_folders(h.account)
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.role == role)
        .unwrap()
}

async fn sync_inbox(sync: &ImapSynchronizer, h: &Harness, session: &mut dyn ImapSession) -> super::FolderSyncReport {
    let inbox = folder(h, FolderRole::Inbox).await;
    sync.sync_folder(session, &inbox, &CancellationToken::new()).await.unwrap()
}

#[tokio::test]
async fn initial_sync_builds_tree_and_streams_bodies_into_blobs() {
    let h = Harness::new().await;
    let mock = Mock::new(Mock::all_caps());
    let long_body = "Uzun gövde satırı.\r\n".repeat(200);
    for i in 0..3 {
        let raw = sample_message_with_body(&format!("m{i}@x"), &format!("Rapor {i}"), &long_body);
        mock.deliver("INBOX", &raw, MessageFlags::default());
    }
    let sync = synchronizer(&h, SyncOptions { chunk_size: 1024, ..SyncOptions::default() });
    let mut session = mock.session();

    let folders = sync.sync_folder_tree(&mut session).await.unwrap();
    assert_eq!(folders.len(), 2);
    assert!(folders.iter().any(|f| f.role == FolderRole::Archive && f.name == "Arşiv"));
    // İkinci tur aynı klasörleri yeniden eklemez.
    assert_eq!(sync.sync_folder_tree(&mut session).await.unwrap().len(), 2);

    let report = sync_inbox(&sync, &h, &mut session).await;
    assert_eq!(report.ingested, 3);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE body_state = 'full'").await, 3);
    assert_eq!(h.count("SELECT COUNT(*) FROM attachments WHERE filename = 'rapor.bin' AND size_bytes = 10").await, 3);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE raw_blob_hash IS NOT NULL AND body_text_blob_hash IS NOT NULL").await, 3);
    assert!(mock.log_contains("CHUNK 1 Full 1024"), "gövde parça parça indirilmeli");

    let inbox = folder(&h, FolderRole::Inbox).await;
    assert_eq!(inbox.state.uid_validity, Some(1));
    assert_eq!(inbox.state.uid_next, Some(4));
    assert!(inbox.state.highest_modseq.is_some());

    // Değişiklik yokken ikinci tur hiçbir şey indirmez.
    let again = sync_inbox(&sync, &h, &mut session).await;
    assert_eq!(again, super::FolderSyncReport::default());
}

async fn delta_scenario(caps: ImapCapabilities) -> (Harness, Mock) {
    let h = Harness::new().await;
    let mock = Mock::new(caps);
    let a = mock.deliver("INBOX", &sample_message("a@x", "A"), MessageFlags::default());
    let b = mock.deliver("INBOX", &sample_message("b@x", "B"), MessageFlags::default());
    let sync = synchronizer(&h, SyncOptions::default());
    let mut session = mock.session();
    sync.sync_folder_tree(&mut session).await.unwrap();
    sync_inbox(&sync, &h, &mut session).await;

    // Başka bir istemci: a okundu, b silindi, c geldi.
    mock.set_flags("INBOX", a, MessageFlags { read: true, ..MessageFlags::default() });
    mock.expunge("INBOX", b);
    mock.deliver("INBOX", &sample_message("c@x", "C"), MessageFlags::default());

    let report = sync_inbox(&sync, &h, &mut session).await;
    assert_eq!(report.flags_changed, 1, "{caps:?}");
    assert_eq!(report.removed, 1, "{caps:?}");
    assert_eq!(report.ingested, 1, "{caps:?}");
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 2);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE is_read = 1").await, 1);
    (h, mock)
}

#[tokio::test]
async fn qresync_delta_uses_select_and_skips_search() {
    let (_h, mock) = delta_scenario(Mock::all_caps()).await;
    assert!(mock.log_contains("qresync=true"));
    assert!(!mock.log_contains("UID SEARCH ALL"), "QRESYNC'te küme farkı gerekmez");
}

#[tokio::test]
async fn condstore_delta_without_qresync() {
    let caps = ImapCapabilities { qresync: false, ..Mock::all_caps() };
    let (_h, mock) = delta_scenario(caps).await;
    assert!(mock.log_contains("CHANGEDSINCE"));
    assert!(mock.log_contains("UID SEARCH ALL"));
}

#[tokio::test]
async fn plain_imap_full_comparison() {
    let caps = ImapCapabilities { idle: true, ..ImapCapabilities::default() };
    let (_h, mock) = delta_scenario(caps).await;
    assert!(mock.log_contains("FETCH FLAGS"));
    assert!(!mock.log_contains("CHANGEDSINCE"));
}

#[tokio::test]
async fn uidvalidity_change_resets_folder() {
    let h = Harness::new().await;
    let mock = Mock::new(Mock::all_caps());
    mock.deliver("INBOX", &sample_message("a@x", "A"), MessageFlags::default());
    let sync = synchronizer(&h, SyncOptions::default());
    let mut session = mock.session();
    sync.sync_folder_tree(&mut session).await.unwrap();
    sync_inbox(&sync, &h, &mut session).await;

    mock.server.lock().unwrap().mailboxes.get_mut("INBOX").unwrap().uid_validity = 99;
    let report = sync_inbox(&sync, &h, &mut session).await;
    assert!(report.reset);
    assert_eq!(report.removed, 1);
    assert_eq!(report.ingested, 1);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 1);
    assert_eq!(folder(&h, FolderRole::Inbox).await.state.uid_validity, Some(99));
}

#[tokio::test]
async fn large_messages_are_header_only_and_window_limits_first_sync() {
    let h = Harness::new().await;
    let mock = Mock::new(Mock::all_caps());
    for i in 0..5 {
        mock.deliver("INBOX", &sample_message(&format!("m{i}@x"), "Büyük"), MessageFlags::default());
    }
    let options = SyncOptions {
        initial_window: 3,
        backfill_batch: 1,
        max_auto_download: 100,
        ..SyncOptions::default()
    };
    let sync = synchronizer(&h, options);
    let mut session = mock.session();
    sync.sync_folder_tree(&mut session).await.unwrap();
    let report = sync_inbox(&sync, &h, &mut session).await;
    assert_eq!((report.ingested, report.backfill_remaining), (4, 1), "en yeni 3 + bir eski ileti; biri sonraki tura kalır");
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE body_state = 'headers' AND raw_blob_hash IS NULL").await, 4);
    assert_eq!(h.count("SELECT MIN(remote_uid) FROM messages").await, 2);
    assert!(mock.log_contains("CHUNK 5 Header 0"));

    // Sonraki tur eski iletileri tamamlar; yeni ileti de gelir.
    mock.deliver("INBOX", &sample_message("m5@x", "Yeni"), MessageFlags::default());
    let report = sync_inbox(&sync, &h, &mut session).await;
    assert_eq!((report.ingested, report.backfill_remaining), (2, 0));
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 6, "sunucudaki tüm iletiler yerelde");
    let report = sync_inbox(&sync, &h, &mut session).await;
    assert_eq!((report.ingested, report.backfill_remaining), (0, 0));
}

async fn worker_fixture(caps: ImapCapabilities) -> (Harness, Mock, CancellationToken, tokio::task::JoinHandle<rustlook_core::DomainResult<()>>, Arc<tokio::sync::Notify>) {
    let h = Harness::new().await;
    let mock = Mock::new(caps);
    let sync = synchronizer(&h, SyncOptions::default());
    let worker = ImapWorker::new(Arc::new(mock.clone()), sync, WorkerSettings::default(), None);
    let waker = worker.waker();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(worker.run(cancel.clone()));
    (h, mock, cancel, task, waker)
}

async fn eventually<F, Fut>(mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("koşul 2 saniyede sağlanmadı");
}

#[tokio::test]
async fn worker_syncs_on_idle_and_pushes_local_changes() {
    let (h, mock, cancel, task, waker) = worker_fixture(Mock::all_caps()).await;
    let uid = mock.deliver("INBOX", &sample_message("w1@x", "İlk"), MessageFlags::default());
    eventually(|| async { h.count("SELECT COUNT(*) FROM messages").await == 1 }).await;

    // IDLE sırasında yeni ileti → sunucu bildirimi → delta.
    mock.deliver("INBOX", &sample_message("w2@x", "İkinci"), MessageFlags::default());
    eventually(|| async { h.count("SELECT COUNT(*) FROM messages").await == 2 }).await;

    // Yerel bayrak değişikliği → kuyruk → IDLE bölünür → sunucuya STORE.
    let id = h
        .storage
        .read()
        .list_messages(folder(&h, FolderRole::Inbox).await.id, None, 10)
        .await
        .unwrap()
        .items
        .into_iter()
        .find(|m| m.subject == "İlk")
        .unwrap()
        .id;
    h.storage
        .writer()
        .set_flags(vec![id], FlagChange { read: Some(true), flagged: Some(true), ..FlagChange::default() })
        .await
        .unwrap();
    waker.notify_one();
    eventually(|| async { mock.flags_of("INBOX", uid).is_some_and(|f| f.read && f.flagged) }).await;
    eventually(|| async { h.count("SELECT COUNT(*) FROM sync_queue WHERE state = 'succeeded'").await == 1 }).await;

    // Yerel taşıma → sunucuda MOVE, yeni UID bağlanır, kopya oluşmaz.
    let archive = folder(&h, FolderRole::Archive).await;
    h.storage.writer().move_messages(vec![id], archive.id).await.unwrap();
    waker.notify_one();
    eventually(|| async { mock.uids("Arşiv").len() == 1 }).await;
    eventually(|| async { h.count("SELECT COUNT(*) FROM sync_queue WHERE state = 'succeeded'").await == 2 }).await;
    let location = h.store().remote_location(id).await.unwrap();
    assert_eq!(location.folder_id, archive.id);
    assert_eq!(location.remote_uid, Some(mock.uids("Arşiv")[0]));
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 2);

    cancel.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn rejected_move_is_rolled_back() {
    let (h, mock, cancel, task, waker) = worker_fixture(Mock::all_caps()).await;
    mock.deliver("INBOX", &sample_message("r1@x", "Taşınamaz"), MessageFlags::default());
    eventually(|| async { h.count("SELECT COUNT(*) FROM messages").await == 1 }).await;
    let inbox = folder(&h, FolderRole::Inbox).await;
    let archive = folder(&h, FolderRole::Archive).await;
    // Sunucudaki hedef kutu kayboldu.
    mock.server.lock().unwrap().mailboxes.remove("Arşiv");
    let id = h.storage.read().list_messages(inbox.id, None, 10).await.unwrap().items[0].id;
    let moved = h.storage.writer().move_messages(vec![id], archive.id).await.unwrap();
    assert_eq!(moved, vec![id]);
    waker.notify_one();
    eventually(|| async { h.count("SELECT COUNT(*) FROM sync_queue WHERE state = 'dead'").await == 1 }).await;
    let location = h.store().remote_location(id).await.unwrap();
    assert_eq!(location.folder_id, inbox.id, "kalıcı hata yerel taşımayı geri almalı");
    cancel.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn worker_stops_on_auth_failure() {
    let h = Harness::new().await;
    let mock = Mock::new(Mock::all_caps());
    mock.server.lock().unwrap().fail_logins = Some(DomainError::AuthRequired("parola yanlış".into()));
    let worker = ImapWorker::new(Arc::new(mock.clone()), synchronizer(&h, SyncOptions::default()), WorkerSettings::default(), None);
    let status = worker.status();
    let result = worker.run(CancellationToken::new()).await;
    assert!(matches!(result, Err(DomainError::AuthRequired(_))));
    assert!(matches!(&*status.borrow(), WorkerStatus::AuthRequired(_)));
    assert_eq!(mock.server.lock().unwrap().connections, 1, "kimlik hatası yeniden denenmez");
}

#[tokio::test]
async fn worker_reconnects_with_backoff_after_network_errors() {
    let h = Harness::new().await;
    let mock = Mock::new(Mock::all_caps());
    mock.server.lock().unwrap().fail_logins = Some(DomainError::Network("bağlantı reddedildi".into()));
    let settings = WorkerSettings {
        reconnect: crate::resilience::BackoffPolicy {
            base: Duration::from_millis(20),
            max: Duration::from_millis(80),
            max_attempts: 0,
        },
        ..WorkerSettings::default()
    };
    let worker = ImapWorker::new(Arc::new(mock.clone()), synchronizer(&h, SyncOptions::default()), settings, None);
    let status = worker.status();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(worker.run(cancel.clone()));
    eventually(|| async { mock.server.lock().unwrap().connections >= 4 }).await;
    assert!(matches!(*status.borrow(), WorkerStatus::Offline(_)));
    // Sunucu düzelince işçi bağlanır ve senkronize eder.
    mock.deliver("INBOX", &sample_message("ok@x", "Düzeldi"), MessageFlags::default());
    mock.server.lock().unwrap().fail_logins = None;
    eventually(|| async { h.count("SELECT COUNT(*) FROM messages").await == 1 }).await;
    cancel.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn append_command_streams_sent_copy_and_links_uid() {
    use super::commands::{IMAP_OPS, execute};
    use rustlook_core::model::{AppendPayload, NewCommand, NewMessage, OpKind, TargetKind};
    use std::collections::HashMap;

    let h = Harness::new().await;
    let mock = Mock::new(Mock::all_caps());
    mock.add_mailbox("Sent", FolderRole::Sent);
    let sync = synchronizer(&h, SyncOptions::default());
    let mut session = mock.session();
    let folders: HashMap<_, _> = sync
        .sync_folder_tree(&mut session)
        .await
        .unwrap()
        .into_iter()
        .map(|f| (f.id, f))
        .collect();
    let sent = folder(&h, FolderRole::Sent).await;

    let raw = sample_message_with_body("giden@x", "Gönderildi", &"satır\r\n".repeat(5000));
    let blob = h.store().store_blob(Box::pin(std::io::Cursor::new(raw.clone()))).await.unwrap();
    let meta = crate::ingest::RemoteMeta {
        uid: 0,
        flags: MessageFlags { read: true, ..MessageFlags::default() },
        modseq: None,
        received_at: None,
        size: blob.size_plain,
    };
    let local = crate::ingest::parse_stored(&h.store(), &blob, meta, &parser_engine::ParseLimits::default(), crate::test_support::T0)
        .await
        .unwrap();
    let ids = h
        .store()
        .ingest_messages(h.account, sent.id, vec![NewMessage { remote_uid: None, ..local }])
        .await
        .unwrap();
    let payload = AppendPayload {
        folder_id: sent.id,
        raw_blob: blob.hash,
        size_bytes: blob.size_plain,
        seen: true,
    };
    h.storage
        .writer()
        .enqueue_command(NewCommand {
            account_id: h.account,
            op_kind: OpKind::Append,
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

    let leased = h.store().lease_commands(h.account, "imap", 5, IMAP_OPS).await.unwrap();
    assert_eq!(leased.len(), 1);
    let execution = execute(&mut session, h.store().as_ref(), &folders, &leased[0]).await;
    assert!(!execution.connection_lost);
    h.store().complete_command(leased[0].id, "imap", execution.result).await.unwrap();

    assert_eq!(mock.raw_of("Sent", 1).unwrap(), raw, "sunucudaki kopya bayt bayt aynı olmalı");
    assert!(mock.flags_of("Sent", 1).unwrap().read);
    assert_eq!(h.store().remote_location(ids[0]).await.unwrap().remote_uid, Some(1));

    // Sonraki senkronizasyon aynı UID'yi yeniden indirmez.
    let report = sync.sync_folder(&mut session, &sent, &CancellationToken::new()).await.unwrap();
    assert_eq!(report.ingested, 0);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 1);
}
