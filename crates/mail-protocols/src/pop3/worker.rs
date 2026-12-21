//! Hesap başına POP3 işçisi: bağlan → indir → saklama kuralı → `QUIT` → bekle.
//!
//! POP3'te sunucu itme bildirimi (IDLE) yoktur; işçi yoklama aralığında veya
//! uyandırıldığında yeni bir oturum açar. Ağ hatalarında geri çekilir,
//! kimlik doğrulama hatasında durur.
//!
//! POP3 hesabında bayrak, taşıma ve klasör değişiklikleri yalnızca yereldir;
//! kuyruğa düşen bu komutlar sunucuya gitmeden başarılı sayılır ki kuyruk
//! birikmesin. Gönderim komutları SMTP işçisine aittir.

use super::session::Pop3Connect;
use super::sync::Pop3Synchronizer;
use crate::imap::WorkerStatus;
use crate::resilience::{Backoff, BackoffPolicy, Connectivity, ConnectivityMonitor, sleep_or_cancel};
use rustlook_core::ids::AccountId;
use rustlook_core::model::{CommandResult, OpKind};
use rustlook_core::ports::MailSyncStore;
use rustlook_core::{DomainError, DomainResult};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

/// POP3 hesabında yalnızca yerel olan, sunucuya gitmeyen komutlar.
pub const POP3_LOCAL_OPS: &[OpKind] = &[
    OpKind::SetFlags,
    OpKind::Move,
    OpKind::Copy,
    OpKind::Delete,
    OpKind::Expunge,
    OpKind::SaveDraft,
    OpKind::Append,
    OpKind::CreateFolder,
    OpKind::RenameFolder,
    OpKind::DeleteFolder,
];

/// POP3 işçi ayarları.
#[derive(Debug, Clone, Copy)]
pub struct Pop3WorkerSettings {
    /// Yoklama aralığı.
    pub poll_interval: Duration,
    /// Yeniden bağlanma politikası.
    pub reconnect: BackoffPolicy,
    /// Yeni ileti işlenen turdan sonra sıradaki parti için bekleme.
    pub batch_pause: Duration,
    /// Gmail "indirildi" işaretini geç işlediğinde yeniden deneme aralıkları
    /// (toplam ~2 dakika; sonra normal aralığa dönülür).
    pub stale_retry: [Duration; 5],
}

impl Default for Pop3WorkerSettings {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(5 * 60),
            reconnect: BackoffPolicy::NETWORK,
            batch_pause: Duration::from_secs(1),
            stale_retry: [3, 8, 15, 30, 60].map(Duration::from_secs),
        }
    }
}

/// Bir turun sonucu.
enum Round {
    /// Yeni ileti işlendi; sunucu sıradaki partiyi verebilir.
    More,
    /// Gmail listesi henüz güncellenmemiş (yalnız bilinen iletiler).
    Stale,
    /// Yapılacak bir şey yok.
    Done,
}

/// POP3 hesap işçisi.
pub struct Pop3Worker {
    connect: Arc<dyn Pop3Connect>,
    sync: Pop3Synchronizer,
    store: Arc<dyn MailSyncStore>,
    account_id: AccountId,
    settings: Pop3WorkerSettings,
    owner: String,
    wake: Arc<Notify>,
    connectivity: Option<ConnectivityMonitor>,
    status: watch::Sender<WorkerStatus>,
    schedule: Option<crate::schedule::SyncSchedule>,
}

impl std::fmt::Debug for Pop3Worker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pop3Worker")
            .field("owner", &self.owner)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl Pop3Worker {
    /// Yeni işçi.
    #[must_use]
    pub fn new(
        connect: Arc<dyn Pop3Connect>,
        sync: Pop3Synchronizer,
        store: Arc<dyn MailSyncStore>,
        account_id: AccountId,
        settings: Pop3WorkerSettings,
        connectivity: Option<ConnectivityMonitor>,
    ) -> Self {
        let (status, _) = watch::channel(WorkerStatus::Connecting);
        Self {
            connect,
            sync,
            store,
            account_id,
            settings,
            owner: format!("pop3:{account_id}"),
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

    /// "Şimdi denetle" tetikleyicisi.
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

    /// Yerel-yalnız komutları sunucuya gitmeden tamamlar.
    async fn settle_local_commands(&self) -> DomainResult<()> {
        loop {
            let leased = self.store.lease_commands(self.account_id, &self.owner, 100, POP3_LOCAL_OPS).await?;
            if leased.is_empty() {
                return Ok(());
            }
            for command in leased {
                let done = CommandResult::Succeeded {
                    new_remote_uid: None,
                    new_remote_id: None,
                };
                self.store.complete_command(command.id, &self.owner, done).await?;
            }
        }
    }

    async fn one_round(&self, cancel: &CancellationToken) -> DomainResult<Round> {
        self.settle_local_commands().await?;
        let mut session = self.connect.connect().await?;
        self.set_status(WorkerStatus::Syncing);
        let report = self.sync.sync(session.as_mut(), cancel).await?;
        tracing::info!(?report, "POP3 turu bitti");
        // Sunucu iletileri partiler halinde sunuyorsa (Gmail ~250) ve bu turda
        // yeni ileti işlendiyse sonraki parti için hemen yeniden bağlanılır.
        Ok(if report.had_new && (report.downloaded + report.skipped_old) > 0 {
            Round::More
        } else if report.stale_listing {
            Round::Stale
        } else {
            Round::Done
        })
    }

    /// İptal edilene veya kimlik doğrulama gerekene kadar çalışır.
    ///
    /// # Errors
    /// Kimlik doğrulama hatası (kullanıcının yeniden oturum açması gerekir).
    pub async fn run(self, cancel: CancellationToken) -> DomainResult<()> {
        let mut backoff = Backoff::new(self.settings.reconnect);
        // Gmail listesi bayat kaldığında (yeni parti henüz açılmadı) kaçıncı
        // yeniden denemedeyiz; `None` = normal bekleme.
        let mut stale_try: Option<usize> = Some(0);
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
            self.set_status(WorkerStatus::Connecting);
            match self.one_round(&cancel).await {
                Ok(Round::More) => {
                    backoff.reset();
                    stale_try = Some(0);
                    if sleep_or_cancel(self.settings.batch_pause, &cancel).await.is_err() {
                        break;
                    }
                }
                Ok(Round::Stale) if let Some(delay) = stale_try.and_then(|i| self.settings.stale_retry.get(i).copied()) => {
                    backoff.reset();
                    stale_try = stale_try.map(|i| i + 1);
                    tracing::info!(?delay, "POP3 listesi henüz güncellenmedi; sıradaki parti için yeniden denenecek");
                    if sleep_or_cancel(delay, &cancel).await.is_err() {
                        break;
                    }
                }
                Ok(_) => {
                    backoff.reset();
                    self.set_status(WorkerStatus::Idle);
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        () = self.wake.notified() => {}
                        () = self.next_poll() => {}
                    }
                    stale_try = Some(0);
                }
                Err(DomainError::Cancelled) => break,
                Err(DomainError::AuthRequired(message)) => {
                    tracing::warn!(%message, "POP3 kimlik doğrulaması gerekli; işçi duruyor");
                    self.set_status(WorkerStatus::AuthRequired(message.clone()));
                    return Err(DomainError::AuthRequired(message));
                }
                Err(error) => {
                    if let Some(monitor) = &self.connectivity {
                        monitor.report_failure();
                    }
                    let delay = backoff.fail().unwrap_or(self.settings.reconnect.max);
                    tracing::warn!(%error, ?delay, "POP3 turu başarısız; yeniden denenecek");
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
