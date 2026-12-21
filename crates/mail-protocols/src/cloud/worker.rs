//! Bulut hesabı işçisi: kuyruk → klasör ağacı → klasör deltaları → bekle.
//!
//! Graph ve EWS'te masaüstü istemci için itme bildirimi (IDLE) yoktur; işçi
//! kısa aralıklarla gelen kutusunu, daha seyrek tüm klasörleri yoklar. Yerel bir
//! değişiklik (uyandırma) beklemeyi keser.

use super::commands::{self, CLOUD_OPS, ItemCommands};
use crate::imap::WorkerStatus;
use crate::smtp::SmtpTransport;
use crate::resilience::{Backoff, BackoffPolicy, Connectivity, ConnectivityMonitor, sleep_or_cancel};
use rustlook_core::ids::{AccountId, FolderId};
use rustlook_core::model::{FolderRole, SyncFolder};
use rustlook_core::ports::MailSyncStore;
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

/// Hesabın delta senkronizasyon motoru (Graph veya EWS).
#[async_trait::async_trait]
pub trait DeltaEngine: Send + Sync + 'static {
    /// Klasör ağacını eşler; güncel yerel klasörleri döndürür.
    async fn sync_tree(&self) -> DomainResult<Vec<SyncFolder>>;

    /// Tek klasörü eşler.
    async fn sync_folder(&self, folder: &SyncFolder, cancel: &CancellationToken) -> DomainResult<()>;
}

/// İşçi ayarları.
#[derive(Debug, Clone, Copy)]
pub struct CloudWorkerSettings {
    /// Gelen Kutusu yoklama aralığı.
    pub inbox_interval: Duration,
    /// Tüm klasörlerin turu.
    pub full_sync_interval: Duration,
    /// Tur başına kiralanacak komut.
    pub command_batch: u32,
    /// Hata sonrası geri çekilme.
    pub reconnect: BackoffPolicy,
}

impl Default for CloudWorkerSettings {
    fn default() -> Self {
        Self {
            inbox_interval: Duration::from_secs(60),
            full_sync_interval: Duration::from_secs(15 * 60),
            command_batch: 50,
            reconnect: BackoffPolicy::NETWORK,
        }
    }
}

/// Graph/EWS hesap işçisi.
pub struct CloudWorker {
    engine: Arc<dyn DeltaEngine>,
    service: Arc<dyn ItemCommands>,
    store: Arc<dyn MailSyncStore>,
    account_id: AccountId,
    settings: CloudWorkerSettings,
    owner: String,
    wake: Arc<Notify>,
    connectivity: Option<ConnectivityMonitor>,
    status: watch::Sender<WorkerStatus>,
    large_send: Option<Arc<dyn SmtpTransport>>,
}

impl std::fmt::Debug for CloudWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudWorker")
            .field("owner", &self.owner)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl CloudWorker {
    /// Yeni işçi. `owner` kuyruk kiralarında görünen addır (ör. `graph:<hesap>`).
    #[must_use]
    pub fn new(
        engine: Arc<dyn DeltaEngine>,
        service: Arc<dyn ItemCommands>,
        store: Arc<dyn MailSyncStore>,
        account_id: AccountId,
        owner: String,
        settings: CloudWorkerSettings,
        connectivity: Option<ConnectivityMonitor>,
    ) -> Self {
        let (status, _) = watch::channel(WorkerStatus::Connecting);
        Self {
            engine,
            service,
            store,
            account_id,
            settings,
            owner,
            wake: Arc::new(Notify::new()),
            connectivity,
            status,
            large_send: None,
        }
    }

    /// Servisin MIME sınırını aşan iletiler için SMTP yedeği (Graph: ~3 MB).
    #[must_use]
    pub fn with_large_send_fallback(mut self, smtp: Arc<dyn SmtpTransport>) -> Self {
        self.large_send = Some(smtp);
        self
    }

    /// Kuyruğa komut eklendiğinde çağrılacak tetikleyici.
    #[must_use]
    pub fn waker(&self) -> Arc<Notify> {
        Arc::clone(&self.wake)
    }

    /// Durum aboneliği.
    #[must_use]
    pub fn status(&self) -> watch::Receiver<WorkerStatus> {
        self.status.subscribe()
    }

    fn set_status(&self, status: WorkerStatus) {
        self.status.send_if_modified(|current| {
            let changed = *current != status;
            *current = status;
            changed
        });
    }

    async fn drain_commands(&self, folders: &HashMap<FolderId, SyncFolder>) -> DomainResult<()> {
        loop {
            let leased = self
                .store
                .lease_commands(self.account_id, &self.owner, self.settings.command_batch, CLOUD_OPS)
                .await?;
            if leased.is_empty() {
                return Ok(());
            }
            for command in leased {
                let execution =
                    commands::execute_with(self.service.as_ref(), self.store.as_ref(), folders, &command, self.large_send.as_deref()).await;
                self.store.complete_command(command.id, &self.owner, execution.result).await?;
                if let Some(message) = execution.auth_required {
                    return Err(DomainError::AuthRequired(message));
                }
            }
        }
    }

    async fn round(&self, full: bool, cancel: &CancellationToken) -> DomainResult<()> {
        self.set_status(WorkerStatus::Syncing);
        let folders = self.engine.sync_tree().await?;
        let by_id: HashMap<FolderId, SyncFolder> = folders.iter().map(|f| (f.id, f.clone())).collect();
        self.drain_commands(&by_id).await?;
        for folder in folders.iter().filter(|f| f.sync_enabled && f.remote_id.is_some()) {
            if !full && folder.role != FolderRole::Inbox {
                continue;
            }
            match self.engine.sync_folder(folder, cancel).await {
                Ok(()) => {}
                Err(DomainError::Validation(message) | DomainError::NotFound { id: message, .. }) => {
                    tracing::warn!(folder = %folder.id, %message, "klasör senkronize edilemedi");
                }
                Err(error) => return Err(error),
            }
        }
        self.drain_commands(&by_id).await
    }

    /// İptal edilene veya kimlik doğrulama gerekene kadar çalışır.
    ///
    /// # Errors
    /// Kimlik doğrulama hatası.
    pub async fn run(self, cancel: CancellationToken) -> DomainResult<()> {
        let mut backoff = Backoff::new(self.settings.reconnect);
        let mut last_full: Option<tokio::time::Instant> = None;
        loop {
            if cancel.is_cancelled() {
                break;
            }
            if let Some(monitor) = &self.connectivity
                && monitor.current() == Connectivity::Offline
            {
                self.set_status(WorkerStatus::Offline(None));
                tokio::select! {
                    () = cancel.cancelled() => break,
                    result = monitor.wait_online() => result?,
                }
            }
            let full = last_full.is_none_or(|t| t.elapsed() >= self.settings.full_sync_interval);
            match self.round(full, &cancel).await {
                Ok(()) => {
                    backoff.reset();
                    if full {
                        last_full = Some(tokio::time::Instant::now());
                    }
                    self.set_status(WorkerStatus::Idle);
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        () = self.wake.notified() => {}
                        () = tokio::time::sleep(self.settings.inbox_interval) => {}
                    }
                }
                Err(DomainError::Cancelled) => break,
                Err(DomainError::AuthRequired(message)) => {
                    tracing::warn!(%message, owner = %self.owner, "kimlik doğrulaması gerekli; işçi duruyor");
                    self.set_status(WorkerStatus::AuthRequired(message.clone()));
                    return Err(DomainError::AuthRequired(message));
                }
                Err(error) => {
                    if let Some(monitor) = &self.connectivity {
                        monitor.report_failure();
                    }
                    let delay = backoff.fail().unwrap_or(self.settings.reconnect.max);
                    tracing::warn!(%error, ?delay, owner = %self.owner, "senkronizasyon turu başarısız");
                    self.set_status(WorkerStatus::Offline(Some(error.to_string())));
                    if sleep_or_cancel(delay, &cancel).await.is_err() {
                        break;
                    }
                }
            }
        }
        self.set_status(WorkerStatus::Stopped);
        Ok(())
    }
}
