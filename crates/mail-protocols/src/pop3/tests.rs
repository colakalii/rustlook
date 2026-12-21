//! POP3 senkronizasyonu ve işçisi: bellek içi sunucu + gerçek (şifreli SQLite) depo.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use super::mock::MockPop3;
use super::session::Pop3Connect;
use super::sync::{Pop3Options, Pop3Retention, Pop3Synchronizer};
use super::worker::{Pop3Worker, Pop3WorkerSettings};
use crate::imap::WorkerStatus;
use crate::test_support::{Harness, sample_message};
use rustlook_core::DomainError;
use rustlook_core::model::{FlagChange, FolderRole};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn synchronizer(h: &Harness, retention: Pop3Retention) -> Pop3Synchronizer {
    let options = Pop3Options {
        batch_size: 8,
        retention,
        ..Pop3Options::default()
    };
    Pop3Synchronizer::new(h.store(), h.clock.clone(), h.account, options)
}

fn server_with(count: usize) -> MockPop3 {
    let mock = MockPop3::new();
    for i in 0..count {
        mock.deliver(&format!("U{i}"), &sample_message(&format!("p{i}@x"), &format!("POP3 {i}")));
    }
    mock
}

async fn round(sync: &Pop3Synchronizer, mock: &MockPop3) -> rustlook_core::DomainResult<super::Pop3SyncReport> {
    let mut session = mock.connect().await?;
    sync.sync(session.as_mut(), &CancellationToken::new()).await
}

async fn inbox(h: &Harness) -> rustlook_core::ids::FolderId {
    h.store()
        .sync_folders(h.account)
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.role == FolderRole::Inbox)
        .unwrap()
        .id
}

#[tokio::test]
async fn downloads_each_message_exactly_once_in_pipelined_batches() {
    let h = Harness::new().await;
    let mock = server_with(21);
    let sync = synchronizer(&h, Pop3Retention::default());

    let report = round(&sync, &mock).await.unwrap();
    assert_eq!((report.on_server, report.downloaded, report.failed, report.deleted_on_server), (21, 21, 0, 0));
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE raw_blob_hash IS NOT NULL AND body_state = 'full'").await, 21);
    assert_eq!(h.count("SELECT COUNT(*) FROM folders WHERE role IN ('inbox', 'sent', 'drafts', 'trash')").await, 4);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages WHERE is_read = 0").await, 21);
    let retr: Vec<String> = mock.log().into_iter().filter(|l| l.starts_with("RETR")).collect();
    assert_eq!(retr.len(), 3, "21 ileti 8'lik partilerle 3 boru hattı turunda inmeli: {retr:?}");

    mock.deliver("U99", &sample_message("yeni@x", "Yeni"));
    let report = round(&sync, &mock).await.unwrap();
    assert_eq!((report.on_server, report.downloaded), (22, 1), "yalnızca yeni ileti inmeli");
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 22);
    assert_eq!(mock.uidls().len(), 22, "varsayılan kural sunucudan silmez");
}

#[tokio::test]
async fn locally_deleted_message_is_not_downloaded_again() {
    let h = Harness::new().await;
    let mock = server_with(3);
    let sync = synchronizer(&h, Pop3Retention::default());
    round(&sync, &mock).await.unwrap();
    let inbox = inbox(&h).await;
    assert_eq!(h.store().remove_remote_ids(inbox, vec!["pop3:U1".into()]).await.unwrap(), 1);

    let report = round(&sync, &mock).await.unwrap();
    assert_eq!(report.downloaded, 0);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 2);
}

#[tokio::test]
async fn retention_rules_delete_only_after_durable_local_copy() {
    let h = Harness::new().await;
    let mock = server_with(4);
    let sync = synchronizer(
        &h,
        Pop3Retention::LeaveOnServer {
            delete_after_days: Some(7),
            delete_when_removed_locally: true,
        },
    );
    let report = round(&sync, &mock).await.unwrap();
    assert_eq!((report.downloaded, report.deleted_on_server), (4, 0));

    // Kullanıcı U2'yi kalıcı sildi: sunucudan da silinir.
    let inbox = inbox(&h).await;
    h.store().remove_remote_ids(inbox, vec!["pop3:U2".into()]).await.unwrap();
    let report = round(&sync, &mock).await.unwrap();
    assert_eq!(report.deleted_on_server, 1);
    assert_eq!(mock.uidls(), vec!["U0", "U1", "U3"]);

    // 7 gün dolunca kalanlar da silinir; yerel kopyalar kalır.
    h.clock.advance(7 * DAY_MS);
    let report = round(&sync, &mock).await.unwrap();
    assert_eq!(report.deleted_on_server, 3);
    assert!(mock.uidls().is_empty());
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 3);
    assert_eq!(h.count("SELECT COUNT(*) FROM pop3_uidls").await, 0, "silinen UIDL'ler defterden çıkmalı");
    let log = mock.log();
    let dele = log.iter().position(|l| l.starts_with("DELE")).unwrap();
    assert_eq!(log[dele + 1], "QUIT", "silmeler QUIT ile kalıcı olur");
}

#[tokio::test]
async fn delete_after_download_empties_server() {
    let h = Harness::new().await;
    let mock = server_with(5);
    let sync = synchronizer(&h, Pop3Retention::DeleteAfterDownload);
    let report = round(&sync, &mock).await.unwrap();
    assert_eq!((report.downloaded, report.deleted_on_server), (5, 5));
    assert!(mock.uidls().is_empty());
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 5);
}

#[tokio::test]
async fn dropped_connection_loses_nothing_and_never_duplicates() {
    let h = Harness::new().await;
    let mock = server_with(20);
    mock.server.lock().unwrap().drop_on_retr = Some("U12".into());
    let sync = synchronizer(&h, Pop3Retention::DeleteAfterDownload);

    let result = round(&sync, &mock).await;
    assert!(matches!(result, Err(DomainError::Network(_))), "{result:?}");
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 12, "kopmadan önce inenler yazılmış olmalı");
    assert_eq!(mock.uidls().len(), 20, "QUIT olmadan sunucudan hiçbir şey silinmez");

    mock.server.lock().unwrap().drop_on_retr = None;
    let report = round(&sync, &mock).await.unwrap();
    assert_eq!(report.downloaded, 8);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 20);
    assert!(mock.uidls().is_empty());
}

#[tokio::test]
async fn message_that_keeps_dropping_the_connection_does_not_block_the_rest() {
    let h = Harness::new().await;
    let mock = server_with(20);
    mock.server.lock().unwrap().drop_on_retr = Some("U3".into());
    let sync = synchronizer(&h, Pop3Retention::default());

    for _ in 0..3 {
        assert!(matches!(round(&sync, &mock).await, Err(DomainError::Network(_))));
    }
    // Üç denemeden sonra sorunlu ileti atlanır, kalanlar iner.
    let report = round(&sync, &mock).await.unwrap();
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 19);
    assert_eq!(report.failed, 1);
    assert_eq!(mock.uidls().len(), 20, "atlanan ileti sunucuda kalır");
}

#[tokio::test]
async fn rejected_message_is_retried_next_round() {
    let h = Harness::new().await;
    let mock = server_with(3);
    mock.server.lock().unwrap().reject_retr = Some("U1".into());
    let sync = synchronizer(&h, Pop3Retention::DeleteAfterDownload);
    let report = round(&sync, &mock).await.unwrap();
    assert_eq!((report.downloaded, report.failed, report.deleted_on_server), (2, 1, 2));
    assert_eq!(mock.uidls(), vec!["U1"], "indirilemeyen ileti sunucuda kalmalı");

    mock.server.lock().unwrap().reject_retr = None;
    let report = round(&sync, &mock).await.unwrap();
    assert_eq!(report.downloaded, 1);
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 3);
}

#[tokio::test]
async fn server_without_uidl_is_refused() {
    let h = Harness::new().await;
    let mock = server_with(1);
    mock.server.lock().unwrap().caps.uidl = false;
    let result = round(&synchronizer(&h, Pop3Retention::default()), &mock).await;
    assert!(matches!(result, Err(DomainError::Validation(_))));
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 0);
}

#[tokio::test]
async fn worker_polls_settles_local_commands_and_stops_on_auth_failure() {
    let h = Harness::new().await;
    let mock = server_with(2);
    let store = h.store();
    let worker = Pop3Worker::new(
        Arc::new(mock.clone()),
        synchronizer(&h, Pop3Retention::default()),
        Arc::clone(&store),
        h.account,
        Pop3WorkerSettings {
            poll_interval: Duration::from_secs(3600),
            ..Pop3WorkerSettings::default()
        },
        None,
    );
    let waker = worker.waker();
    let mut status = worker.status();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(worker.run(cancel.clone()));
    status.wait_for(|s| *s == WorkerStatus::Idle).await.unwrap();
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 2);

    // Yerel bayrak değişikliği kuyruğa düşer; POP3'te sunucuya gitmeden kapanır.
    let ids: Vec<_> = h.storage.read().list_messages(inbox(&h).await, None, 10).await.unwrap().items.into_iter().map(|m| m.id).collect();
    h.storage.writer().set_flags(ids, FlagChange { read: Some(true), ..FlagChange::default() }).await.unwrap();
    mock.deliver("U7", &sample_message("u7@x", "Yeni"));
    waker.notify_one();
    for _ in 0..200 {
        if h.count("SELECT COUNT(*) FROM messages").await == 3
            && h.count("SELECT COUNT(*) FROM sync_queue WHERE state = 'succeeded'").await > 0
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 3);
    assert_eq!(h.count("SELECT COUNT(*) FROM sync_queue WHERE state IN ('pending', 'failed', 'in_flight')").await, 0);

    mock.server.lock().unwrap().fail_logins = Some(DomainError::AuthRequired("parola değişti".into()));
    waker.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap();
    assert!(matches!(result, Err(DomainError::AuthRequired(_))));
    cancel.cancel();
}

#[tokio::test]
async fn since_date_skips_older_messages_and_remembers_them() {
    let h = Harness::new().await;
    let mock = MockPop3::new();
    // Sunucu varış sırası: 2 eski (2025-12-01), sonra 3 yeni (2026-06-01).
    for i in 0..2 {
        mock.deliver(&format!("OLD{i}"), &sample_message(&format!("o{i}@x"), "Eski"));
    }
    for i in 0..3 {
        let raw = String::from_utf8(sample_message(&format!("n{i}@x"), "Yeni"))
            .unwrap()
            .replace("Mon, 01 Dec 2025", "Mon, 01 Jun 2026");
        mock.deliver(&format!("NEW{i}"), raw.as_bytes());
    }
    // 2026-01-01T00:00:00Z
    let since = 1_767_225_600_000;
    let options = Pop3Options {
        batch_size: 2,
        since_ms: Some(since),
        ..Pop3Options::default()
    };
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink_seen = Arc::clone(&seen);
    let sync = Pop3Synchronizer::new(h.store(), h.clock.clone(), h.account, options)
        .with_progress(Arc::new(move |p| sink_seen.lock().unwrap().push((p.done, p.total))));

    let report = round(&sync, &mock).await.unwrap();
    assert_eq!((report.downloaded, report.skipped_old), (3, 2));
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, 3);
    assert_eq!(seen.lock().unwrap().last().copied(), Some((3, 3)));
    assert!(mock.log().iter().any(|l| l.starts_with("TOP")), "tarih yalnız başlıklardan okunmalı");

    let retr_before = mock.log().into_iter().filter(|l| l.starts_with("RETR")).count();
    let report = round(&sync, &mock).await.unwrap();
    assert_eq!((report.downloaded, report.skipped_old), (0, 0), "atlananlar yeniden indirilmemeli");
    let retr_after = mock.log().into_iter().filter(|l| l.starts_with("RETR")).count();
    assert_eq!(retr_before, retr_after);
    assert_eq!(mock.uidls().len(), 5, "atlanan iletiler sunucudan silinmez");
}

fn dated(uidl: &str, date: &str) -> (String, Vec<u8>) {
    let raw = String::from_utf8(sample_message(&format!("{uidl}@x"), uidl)).unwrap().replace("Mon, 01 Dec 2025", date);
    (uidl.to_owned(), raw.into_bytes())
}

#[tokio::test]
async fn gmail_batches_are_followed_until_every_new_message_is_in() {
    let h = Harness::new().await;
    let mock = MockPop3::new();
    {
        let mut server = mock.server.lock().unwrap();
        server.gmail_batch = Some(10);
        // 25 eski (2024) ve araya karışmış 20 yeni (2026) ileti; varış sırası karışık.
        for i in 0..45 {
            let (uidl, raw) = if i % 9 < 5 { dated(&format!("O{i}"), "Mon, 01 Jan 2024") } else { dated(&format!("N{i}"), "Mon, 01 Jun 2026") };
            server.messages.push((uidl, raw));
        }
    }
    let total_new = mock.uidls().iter().filter(|u| u.starts_with('N')).count();
    let options = Pop3Options {
        batch_size: 4,
        since_ms: Some(1_735_689_600_000), // 2025-01-01
        retrieve_skipped: true,
        ..Pop3Options::default()
    };
    let sync = Pop3Synchronizer::new(h.store(), h.clock.clone(), h.account, options);

    let mut rounds = 0;
    loop {
        rounds += 1;
        assert!(rounds < 20, "sonsuz döngü");
        let report = round(&sync, &mock).await.unwrap();
        if !(report.had_new && report.downloaded + report.skipped_old > 0) {
            break;
        }
    }
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, i64::try_from(total_new).unwrap(), "tüm yeni iletiler gelmeli");
    assert_eq!(mock.server.lock().unwrap().popped.len(), 45, "eski iletiler de geçilmeli ki sonraki parti gelsin");
    assert!(rounds >= 5);
}

#[tokio::test]
async fn worker_keeps_going_when_gmail_marks_popped_messages_late() {
    let h = Harness::new().await;
    let mock = MockPop3::new();
    {
        let mut server = mock.server.lock().unwrap();
        server.gmail_batch = Some(10);
        // Gmail "indirildi" işaretini bir sonraki bağlantıya kadar işlemez.
        server.gmail_lag = 2;
        for i in 0..35 {
            let (uidl, raw) = if i % 7 < 3 { dated(&format!("O{i}"), "Mon, 01 Jan 2024") } else { dated(&format!("N{i}"), "Mon, 01 Jun 2026") };
            server.messages.push((uidl, raw));
        }
    }
    let total_new = i64::try_from(mock.uidls().iter().filter(|u| u.starts_with('N')).count()).unwrap();
    let options = Pop3Options { since_ms: Some(1_735_689_600_000), retrieve_skipped: true, ..Pop3Options::default() };
    let worker = Pop3Worker::new(
        Arc::new(mock.clone()),
        Pop3Synchronizer::new(h.store(), h.clock.clone(), h.account, options),
        h.store(),
        h.account,
        Pop3WorkerSettings {
            poll_interval: Duration::from_secs(3600),
            batch_pause: Duration::from_millis(5),
            stale_retry: [Duration::from_millis(20); 5],
            ..Pop3WorkerSettings::default()
        },
        None,
    );
    let cancel = CancellationToken::new();
    let task = tokio::spawn(worker.run(cancel.clone()));
    // Elle "eşitle" demeden (uyandırıcı hiç çağrılmıyor) hepsi gelmeli.
    for _ in 0..500 {
        if h.count("SELECT COUNT(*) FROM messages").await == total_new {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(h.count("SELECT COUNT(*) FROM messages").await, total_new);
    cancel.cancel();
    task.await.unwrap().unwrap();
}
