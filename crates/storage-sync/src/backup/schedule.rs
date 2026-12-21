//! Zamanlanmış otomatik yedek.
//!
//! Ayar `backup_schedule` tablosundadır; parola veritabanında değil işletim
//! sistemi kasasında ([`SecretStore`]) `secret_ref` adıyla durur. Zamanı gelen
//! yedek önce `.partial` uzantılı dosyaya yazılır ve yalnız başarıyla bitince
//! asıl adına taşınır; ardından klasördeki en eski otomatik yedekler
//! `keep_count` sınırına kadar silinir. Başarısız deneme bir saat (aralık daha
//! kısaysa aralık kadar) sonra yinelenir.

use super::{BACKUP_EXTENSION, BackupInfo, create_backup_with};
use crate::storage::Storage;
use rustlook_core::model::{BackupRunStatus, BackupSchedule};
use rustlook_core::ports::{Clock, KeyProvider};
use rustlook_core::secret::{SecretKey, SecretStore};
use rustlook_core::{DomainError, DomainResult};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Otomatik yedek dosya adlarının ön eki (yalnız bu dosyalar budanır).
pub const AUTO_PREFIX: &str = "rustlook-auto-";
/// Prefix used by versions before 0.5.0; such backups are still pruned.
const LEGACY_AUTO_PREFIX: &str = "outlookrust-auto-";
const HOUR_MS: i64 = 3_600_000;
/// Ayar yokken / kapalıyken yeniden bakma aralığı.
const IDLE_RECHECK: Duration = Duration::from_secs(15 * 60);

/// Tamamlanan otomatik yedek.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledBackup {
    /// Yazılan dosya.
    pub path: PathBuf,
    /// Paket bilgisi.
    pub info: BackupInfo,
    /// Budanan eski yedekler.
    pub pruned: Vec<PathBuf>,
}

/// Zamanlayıcı.
pub struct BackupScheduler {
    storage: Arc<Storage>,
    keys: Arc<dyn KeyProvider>,
    secrets: Arc<dyn SecretStore>,
    clock: Arc<dyn Clock>,
    service: String,
    iterations: u32,
    wake: Arc<Notify>,
}

impl std::fmt::Debug for BackupScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupScheduler").field("service", &self.service).finish_non_exhaustive()
    }
}

impl BackupScheduler {
    /// Yeni zamanlayıcı. `service`, parolanın kasadaki servis adıdır.
    #[must_use]
    pub fn new(
        storage: Arc<Storage>,
        keys: Arc<dyn KeyProvider>,
        secrets: Arc<dyn SecretStore>,
        clock: Arc<dyn Clock>,
        service: impl Into<String>,
    ) -> Self {
        Self { storage, keys, secrets, clock, service: service.into(), iterations: super::archive::DEFAULT_ITERATIONS, wake: Arc::new(Notify::new()) }
    }

    /// PBKDF2 iterasyon sayısını değiştirir (testler).
    #[must_use]
    pub fn with_iterations(mut self, iterations: u32) -> Self {
        self.iterations = iterations;
        self
    }

    /// Ayar değişince döngüyü uyandırmak için tutamaç.
    #[must_use]
    pub fn waker(&self) -> Arc<Notify> {
        Arc::clone(&self.wake)
    }

    /// Ayarı ve parolayı kaydeder, döngüyü uyandırır.
    ///
    /// # Errors
    /// Doğrulama, kasa veya depolama hatası.
    pub async fn configure(&self, schedule: BackupSchedule, passphrase: Option<&str>) -> DomainResult<()> {
        let key = SecretKey::new(self.service.clone(), schedule.secret_ref.clone())?;
        if let Some(passphrase) = passphrase {
            if passphrase.chars().count() < super::MIN_PASSPHRASE_CHARS {
                return Err(DomainError::Validation(format!("yedek parolası en az {} karakter olmalı", super::MIN_PASSPHRASE_CHARS)));
            }
            self.secrets.set(&key, &rustlook_core::secret::Secret::from_text(passphrase)).await?;
        } else if schedule.enabled && self.secrets.get(&key).await?.is_none() {
            // Yalnız açık otomatik yedek parola ister; kapatmak için parola gerekmez.
            return Err(DomainError::Validation("otomatik yedek için bir yedek parolası belirleyin".into()));
        }
        self.storage.writer().save_backup_schedule(schedule).await?;
        self.wake.notify_one();
        Ok(())
    }

    /// Sıradaki çalışma (Unix ms); kapalı veya ayar yoksa `None`.
    #[must_use]
    pub fn next_due(schedule: &BackupSchedule, now_ms: i64) -> Option<i64> {
        let next = schedule.next_run_at(now_ms)?;
        match (schedule.last_status, schedule.last_run_at) {
            (Some(BackupRunStatus::Failed), Some(last)) => {
                Some(next.min(last.saturating_add(HOUR_MS)))
            }
            _ => Some(next),
        }
    }

    /// Zamanı geldiyse yedek alır.
    ///
    /// # Errors
    /// Yedek başarısızsa (sonuç ayrıca tabloya yazılır).
    pub async fn run_due(&self) -> DomainResult<Option<ScheduledBackup>> {
        let Some(schedule) = self.storage.read().backup_schedule().await? else { return Ok(None) };
        match Self::next_due(&schedule, self.clock.now_ms()) {
            Some(due) if due <= self.clock.now_ms() => self.run_with(&schedule).await.map(Some),
            _ => Ok(None),
        }
    }

    /// Ayara göre hemen yedek alır ("Şimdi yedekle").
    ///
    /// # Errors
    /// Ayar yoksa, parola kasada yoksa veya yedek başarısızsa.
    pub async fn run_now(&self) -> DomainResult<ScheduledBackup> {
        let schedule = self
            .storage
            .read()
            .backup_schedule()
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "backup_schedule", id: "1".into() })?;
        self.run_with(&schedule).await
    }

    async fn run_with(&self, schedule: &BackupSchedule) -> DomainResult<ScheduledBackup> {
        let result = self.create(schedule).await;
        let writer = self.storage.writer();
        match &result {
            Ok(done) => {
                writer.record_backup_run(BackupRunStatus::Ok, Some(done.path.display().to_string()), None).await?;
                tracing::info!(file = %done.path.display(), pruned = done.pruned.len(), "otomatik yedek alındı");
            }
            Err(e) => {
                writer.record_backup_run(BackupRunStatus::Failed, None, Some(e.to_string())).await?;
                tracing::warn!(error = %e, "otomatik yedek başarısız");
            }
        }
        result
    }

    async fn create(&self, schedule: &BackupSchedule) -> DomainResult<ScheduledBackup> {
        let key = SecretKey::new(self.service.clone(), schedule.secret_ref.clone())?;
        let passphrase = self
            .secrets
            .get(&key)
            .await?
            .ok_or_else(|| DomainError::Validation("yedek parolası işletim sistemi kasasında bulunamadı".into()))?;
        let dir = PathBuf::from(&schedule.target_dir);
        tokio::fs::create_dir_all(&dir).await.map_err(io_err("yedek klasörü"))?;
        let now = self.clock.now_ms();
        let name = file_name(now)?;
        let path = dir.join(&name);
        let partial = dir.join(format!("{name}.partial"));
        let _ = tokio::fs::remove_file(&partial).await;
        let created = create_backup_with(&self.storage, self.keys.as_ref(), &partial, passphrase.expose_text()?, now, self.iterations).await;
        let info = match created {
            Ok(info) => info,
            Err(e) => {
                let _ = tokio::fs::remove_file(&partial).await;
                return Err(e);
            }
        };
        tokio::fs::rename(&partial, &path).await.map_err(io_err("yedek dosyası"))?;
        let pruned = prune(&dir, usize::try_from(schedule.keep_count).unwrap_or(usize::MAX)).await?;
        Ok(ScheduledBackup { path, info, pruned })
    }

    /// Arka plan döngüsü: iptal edilene kadar zamanı gelen yedekleri alır.
    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        loop {
            if let Err(e) = self.run_due().await {
                tracing::debug!(error = %e, "zamanlanmış yedek denemesi bitti");
            }
            let wait = match self.storage.read().backup_schedule().await {
                Ok(Some(schedule)) => Self::next_due(&schedule, self.clock.now_ms()).map_or(IDLE_RECHECK, |due| {
                    let ms = u64::try_from(due.saturating_sub(self.clock.now_ms())).unwrap_or(0);
                    Duration::from_millis(ms).min(IDLE_RECHECK)
                }),
                Ok(None) | Err(_) => IDLE_RECHECK,
            };
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.wake.notified() => {}
                () = tokio::time::sleep(wait) => {}
            }
        }
    }
}

fn io_err(context: &'static str) -> impl Fn(std::io::Error) -> DomainError {
    move |e| DomainError::Storage { context, message: e.to_string(), transient: false }
}

/// `rustlook-auto-20271231-235959.olrbak` (UTC; ada göre sıralama = zamana göre).
fn file_name(now_ms: i64) -> DomainResult<String> {
    let at = chrono::DateTime::from_timestamp_millis(now_ms).ok_or_else(|| DomainError::Validation("geçersiz saat".into()))?;
    Ok(format!("{AUTO_PREFIX}{}.{BACKUP_EXTENSION}", at.format("%Y%m%d-%H%M%S")))
}

/// Klasördeki otomatik yedeklerden en yeni `keep` tanesi dışındakileri siler.
async fn prune(dir: &Path, keep: usize) -> DomainResult<Vec<PathBuf>> {
    let mut entries = tokio::fs::read_dir(dir).await.map_err(io_err("yedek klasörü"))?;
    let mut backups = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(io_err("yedek klasörü"))? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if (name.starts_with(AUTO_PREFIX) || name.starts_with(LEGACY_AUTO_PREFIX)) && name.ends_with(&format!(".{BACKUP_EXTENSION}")) {
            backups.push(entry.path());
        }
    }
    backups.sort();
    let excess = backups.len().saturating_sub(keep.max(1));
    let mut removed = Vec::with_capacity(excess);
    for path in backups.into_iter().take(excess) {
        match tokio::fs::remove_file(&path).await {
            Ok(()) => removed.push(path),
            Err(e) => tracing::warn!(file = %path.display(), error = %e, "eski yedek silinemedi"),
        }
    }
    Ok(removed)
}
