//! Bulut işçisi: sahte motor + sahte servis + gerçek depo.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use super::{CloudWorker, CloudWorkerSettings, DeltaEngine, ItemCommands};
use crate::imap::WorkerStatus;
use crate::test_support::{Harness, sample_message};
use rustlook_core::ids::FolderId;
use rustlook_core::model::{FlagChange, FolderRole, MessageFlags, NewFolder, SyncFolder};
use rustlook_core::ports::{BoxedAsyncRead, MailSyncStore};
use rustlook_core::{DomainError, DomainResult};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

struct FakeEngine {
    store: Arc<dyn MailSyncStore>,
    account: rustlook_core::ids::AccountId,
    synced: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl DeltaEngine for FakeEngine {
    async fn sync_tree(&self) -> DomainResult<Vec<SyncFolder>> {
        self.store.sync_folders(self.account).await
    }

    async fn sync_folder(&self, folder: &SyncFolder, _cancel: &CancellationToken) -> DomainResult<()> {
        self.synced.lock().unwrap().push(folder.name.clone());
        Ok(())
    }
}

#[derive(Default)]
struct FakeService {
    flags: Mutex<Vec<(String, FlagChange)>>,
    deny: Mutex<bool>,
}

#[async_trait::async_trait]
impl ItemCommands for FakeService {
    async fn set_flags(&self, item_id: &str, change: &FlagChange) -> DomainResult<()> {
        if *self.deny.lock().unwrap() {
            return Err(DomainError::AuthRequired("token iptal edildi".into()));
        }
        self.flags.lock().unwrap().push((item_id.to_owned(), *change));
        Ok(())
    }

    async fn move_item(&self, item_id: &str, _destination_folder_id: &str) -> DomainResult<String> {
        Ok(item_id.to_owned())
    }

    async fn send(&self, _message: BoxedAsyncRead, _size: u64) -> DomainResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn worker_syncs_all_folders_drains_commands_and_stops_on_auth() {
    let h = Harness::new().await;
    let store = h.store();
    let inbox = FolderId::new();
    for (id, name, role) in [(inbox, "Gelen", FolderRole::Inbox), (FolderId::new(), "Arşiv", FolderRole::Archive)] {
        store
            .upsert_folder(NewFolder { id, account_id: h.account, parent_id: None, remote_id: Some(name.into()), name: name.into(), role })
            .await
            .unwrap();
    }
    let mut message = crate::ingest::ingest_full(
        &store,
        Box::pin(std::io::Cursor::new(sample_message("a@x", "Bulut"))),
        crate::ingest::RemoteMeta { uid: 0, flags: MessageFlags::default(), modseq: None, received_at: None, size: 0 },
        &parser_engine::ParseLimits::default(),
        crate::test_support::T0,
    )
    .await
    .unwrap();
    message.remote_uid = None;
    message.remote_id = Some("r1".into());
    let ids = store.ingest_messages(h.account, inbox, vec![message]).await.unwrap();

    let engine = Arc::new(FakeEngine { store: Arc::clone(&store), account: h.account, synced: Mutex::default() });
    let service = Arc::new(FakeService::default());
    let worker = CloudWorker::new(
        Arc::clone(&engine) as Arc<dyn DeltaEngine>,
        Arc::clone(&service) as Arc<dyn ItemCommands>,
        Arc::clone(&store),
        h.account,
        "test".into(),
        CloudWorkerSettings { inbox_interval: Duration::from_secs(3600), ..CloudWorkerSettings::default() },
        None,
    );
    let waker = worker.waker();
    let mut status = worker.status();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(worker.run(cancel.clone()));
    status.wait_for(|s| *s == WorkerStatus::Idle).await.unwrap();
    assert_eq!(engine.synced.lock().unwrap().len(), 2, "ilk tur tüm klasörleri kapsamalı");

    // Uyandırma: kuyruktaki bayrak komutu sunucuya gider; ara tur yalnızca Gelen Kutusu'nu yoklar.
    h.storage.writer().set_flags(ids.clone(), FlagChange { read: Some(true), ..FlagChange::default() }).await.unwrap();
    waker.notify_one();
    for _ in 0..200 {
        if !service.flags.lock().unwrap().is_empty() && engine.synced.lock().unwrap().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(service.flags.lock().unwrap()[0].0, "r1");
    assert_eq!(engine.synced.lock().unwrap()[2], "Gelen");

    // Kimlik reddedilince komut kaybolmaz (geçici hata) ve işçi durur.
    *service.deny.lock().unwrap() = true;
    h.storage.writer().set_flags(ids, FlagChange { flagged: Some(true), ..FlagChange::default() }).await.unwrap();
    waker.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap();
    assert!(matches!(result, Err(DomainError::AuthRequired(_))));
    assert!(matches!(*status.borrow(), WorkerStatus::AuthRequired(_)));
    assert_eq!(h.count("SELECT COUNT(*) FROM sync_queue WHERE state IN ('pending', 'failed')").await, 1);
    cancel.cancel();
}
