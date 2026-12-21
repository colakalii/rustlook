//! Hesap başına IMAP işçisi: bağlan → klasör ağacı → kuyruk → senkronizasyon →
//! IDLE (veya yoklama) döngüsü. Ağ hatalarında geri çekilerek yeniden bağlanır,
//! çevrimdışıyken bekler, kimlik doğrulama hatasında durup kullanıcıyı bekler.

use super::commands::{self, IMAP_OPS};
use super::session::{IdleOutcome, ImapConnect, ImapSession};
use super::sync::ImapSynchronizer;
use crate::resilience::{Backoff, BackoffPolicy, ConnectivityMonitor, sleep_or_cancel};
use rustlook_core::ids::FolderId;
use rustlook_core::model::{FolderRole, SyncFolder};
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

/// İşçi ayarları.
#[derive(Debug, Clone, Copy)]
pub struct WorkerSettings {
    /// IDLE yenileme aralığı (RFC 2177: 29 dakikadan kısa).
    pub idle_timeout: Duration,
    /// IDLE yoksa yoklama aralığı.
    pub poll_interval: Duration,
    /// Tüm klasörlerin tam turu (IDLE yalnızca gelen kutusunu izler).
    pub full_sync_interval: Duration,
    /// Tur başına kiralanacak en fazla komut.
    pub command_batch: u32,
    /// Yeniden bağlanma politikası.
    pub reconnect: BackoffPolicy,
}

impl Default for WorkerSettings {
    fn default() -> Self {
        Self {
            idle_timeout: Duration::from_secs(25 * 60),
            poll_interval: Duration::from_secs(5 * 60),
            full_sync_interval: Duration::from_secs(15 * 60),
            command_batch: 50,
            reconnect: BackoffPolicy::NETWORK,
        }
    }
}

/// İşçinin dışarıya bildirdiği durum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerStatus {
    /// Başlatılıyor / bağlanıyor.
    Connecting,
    /// Senkronize ediliyor.
    Syncing,
    /// Boşta (IDLE veya yoklama bekleniyor).
    Idle,
    /// Ağ yok veya son tur başarısız (nedeniyle); yeniden denenecek.
    Offline(Option<String>),
    /// Kimlik doğrulama gerekli; işçi durdu.
    AuthRequired(String),
    /// Durduruldu.
    Stopped,
}

/// Hesap işçisi.
pub struct ImapWorker {
    connect: Arc<dyn ImapConnect>,
    sync: ImapSynchronizer,
    settings: WorkerSettings,
    owner: String,
    wake: Arc<Notify>,
    connectivity: Option<ConnectivityMonitor>,
    status: watch::Sender<WorkerStatus>,
    schedule: Option<crate::schedule::SyncSchedule>,
}

impl std::fmt::Debug for ImapWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImapWorker")
            .field("owner", &self.owner)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl ImapWorker {
    /// Yeni işçi. `connectivity` verilirse çevrimdışıyken bağlanma denenmez.
    #[must_use]
    pub fn new(
        connect: Arc<dyn ImapConnect>,
        sync: ImapSynchronizer,
        settings: WorkerSettings,
        connectivity: Option<ConnectivityMonitor>,
    ) -> Self {
        let owner = format!("imap:{}", sync.account_id());
        let (status, _) = watch::channel(WorkerStatus::Connecting);
        Self {
            connect,
            sync,
            settings,
            owner,
            wake: Arc::new(Notify::new()),
            connectivity,
            status,
            schedule: None,
        }
    }

    /// Otomatik Gönder/Al zamanlaması: verilirse yoklama aralığının yerine
    /// geçer (kullanıcı ayarı canlı izlenir).
    #[must_use]
    pub fn with_schedule(mut self, schedule: crate::schedule::SyncSchedule) -> Self {
        self.schedule = Some(schedule);
        self
    }

    async fn next_poll(&self) {
        match self.schedule.clone() {
            Some(mut schedule) => schedule.wait().await,
            None => tokio::time::sleep(self.settings.poll_interval).await,
        }
    }

    /// Kuyruğa yeni komut eklendiğinde çağrılacak tetikleyici (IDLE'ı böler).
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

    /// İptal edilene veya kimlik doğrulama gerekene kadar çalışır.
    ///
    /// # Errors
    /// Kimlik doğrulama hatası (kullanıcının yeniden oturum açması gerekir).
    pub async fn run(self, cancel: CancellationToken) -> DomainResult<()> {
        let mut backoff = Backoff::new(self.settings.reconnect);
        loop {
            if cancel.is_cancelled() {
                break;
            }
            if let Some(monitor) = &self.connectivity
                && monitor.current() == crate::resilience::Connectivity::Offline
            {
                self.set_status(WorkerStatus::Offline(None));
                tokio::select! {
                    () = cancel.cancelled() => break,
                    result = monitor.wait_online() => result?,
                }
            }
            self.set_status(WorkerStatus::Connecting);
            let outcome = match self.connect.connect().await {
                Ok(mut session) => {
                    backoff.reset();
                    let result = self.session_loop(session.as_mut(), &cancel).await;
                    let _ = session.logout().await;
                    result
                }
                Err(error) => Err(error),
            };
            match outcome {
                Ok(()) | Err(DomainError::Cancelled) => break,
                Err(DomainError::AuthRequired(message)) => {
                    tracing::warn!(%message, "IMAP kimlik doğrulaması gerekli; işçi duruyor");
                    self.set_status(WorkerStatus::AuthRequired(message.clone()));
                    return Err(DomainError::AuthRequired(message));
                }
                Err(error) => {
                    if let Some(monitor) = &self.connectivity {
                        monitor.report_failure();
                    }
                    let delay = backoff.fail().unwrap_or(self.settings.reconnect.max);
                    tracing::warn!(%error, ?delay, "IMAP oturumu düştü; yeniden bağlanılacak");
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

    /// Bağlı oturum üzerindeki ana döngü. Yalnızca hata veya iptalle döner.
    async fn session_loop(&self, session: &mut dyn ImapSession, cancel: &CancellationToken) -> DomainResult<()> {
        let mut last_full_sync: Option<tokio::time::Instant> = None;
        let mut backfill_pending = false;
        loop {
            self.set_status(WorkerStatus::Syncing);
            let folders = self.sync.sync_folder_tree(session).await?;
            let by_id: HashMap<FolderId, SyncFolder> = folders.iter().map(|f| (f.id, f.clone())).collect();
            self.drain_commands(session, &by_id).await?;

            // Eski iletiler geri dolduruluyorsa tüm klasörler beklemeden yeniden turlanır.
            let full_due = backfill_pending || last_full_sync.is_none_or(|t| t.elapsed() >= self.settings.full_sync_interval);
            backfill_pending = false;
            // Gelen Kutusu önce, "Tüm Postalar" en son: büyük arşivin geri doldurulması
            // yeni postanın görünmesini geciktirmesin.
            let mut order: Vec<&SyncFolder> = folders.iter().filter(|f| f.sync_enabled && f.remote_id.is_some()).collect();
            order.sort_by_key(|f| match f.role {
                FolderRole::Inbox => 0,
                FolderRole::Sent => 1,
                FolderRole::All => 3,
                _ => 2,
            });
            for folder in order {
                if !full_due && folder.role != FolderRole::Inbox {
                    continue;
                }
                match self.sync.sync_folder(session, folder, cancel).await {
                    Ok(report) => {
                        backfill_pending |= report.backfill_remaining > 0;
                        tracing::info!(folder = %folder.name, ingested = report.ingested, remaining = report.backfill_remaining, "klasör senkronize edildi");
                    }
                    // Bağlantı hataları oturumu yeniler; tek klasörün sorunu (ör. seçilemeyen
                    // kutu, bozuk ileti) diğer klasörleri durdurmaz.
                    Err(error) if super::sync::is_fatal(&error) => return Err(error),
                    Err(error) => {
                        tracing::warn!(folder = %folder.name, %error, "klasör senkronize edilemedi");
                    }
                }
            }
            if full_due {
                last_full_sync = Some(tokio::time::Instant::now());
            }
            // Senkronizasyon sırasında eklenen komutlar beklemesin.
            self.drain_commands(session, &by_id).await?;

            if backfill_pending {
                if cancel.is_cancelled() {
                    return Err(DomainError::Cancelled);
                }
                continue;
            }
            self.set_status(WorkerStatus::Idle);
            let inbox = folders.iter().find(|f| f.role == FolderRole::Inbox).and_then(|f| f.remote_id.clone());
            match (session.capabilities().idle, inbox) {
                (true, Some(inbox)) => {
                    session.select(&inbox, None).await?;
                    // Zaman aşımı (RFC 2177 yenilemesi), sunucu bildirimi veya yerel
                    // uyandırma: hepsinde döngü başa döner ve delta senkronize edilir.
                    let outcome: IdleOutcome = session.idle(self.settings.idle_timeout, &self.wake, cancel).await?;
                    tracing::trace!(?outcome, "IDLE bitti");
                }
                _ => {
                    tokio::select! {
                        () = cancel.cancelled() => return Err(DomainError::Cancelled),
                        () = self.wake.notified() => {}
                        () = self.next_poll() => {}
                    }
                }
            }
            if cancel.is_cancelled() {
                return Err(DomainError::Cancelled);
            }
        }
    }

    async fn drain_commands(&self, session: &mut dyn ImapSession, folders: &HashMap<FolderId, SyncFolder>) -> DomainResult<()> {
        let store = self.sync.store();
        loop {
            let leased = store
                .lease_commands(self.sync.account_id(), &self.owner, self.settings.command_batch, IMAP_OPS)
                .await?;
            if leased.is_empty() {
                return Ok(());
            }
            for command in leased {
                let execution = commands::execute(session, store.as_ref(), folders, &command).await;
                store.complete_command(command.id, &self.owner, execution.result).await?;
                if execution.connection_lost {
                    // Oturum koptu: kalan komutlar yeniden bağlandıktan sonra.
                    return Err(DomainError::Network("komut yürütülürken bağlantı koptu".into()));
                }
            }
        }
    }
}
