//! Zamanlanmış otomatik yedek: parola kasadan okunur, zamanı gelince yedek
//! alınır, eski yedekler budanır, hata tabloya yazılıp bir saat sonra yinelenir.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use common::Harness;
use outlook_core::model::{BackupRunStatus, BackupSchedule};
use outlook_core::secret::{Secret, SecretKey, SecretStore};
use outlook_core::{DomainError, DomainResult};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use storage_sync::backup::schedule::{AUTO_PREFIX, BackupScheduler};
use storage_sync::backup::verify_backup;

#[derive(Default)]
struct MemorySecrets(Mutex<HashMap<String, Vec<u8>>>);

#[async_trait::async_trait]
impl SecretStore for MemorySecrets {
    async fn get(&self, key: &SecretKey) -> DomainResult<Option<Secret>> {
        Ok(self.0.lock().unwrap().get(&key.to_string()).cloned().map(Secret::new))
    }
    async fn set(&self, key: &SecretKey, secret: &Secret) -> DomainResult<()> {
        self.0.lock().unwrap().insert(key.to_string(), secret.expose().to_vec());
        Ok(())
    }
    async fn delete(&self, key: &SecretKey) -> DomainResult<bool> {
        Ok(self.0.lock().unwrap().remove(&key.to_string()).is_some())
    }
}

const HOUR: i64 = 3_600_000;

fn schedule(dir: &std::path::Path) -> BackupSchedule {
    BackupSchedule {
        enabled: true,
        interval_hours: 24,
        target_dir: dir.display().to_string(),
        keep_count: 2,
        secret_ref: "backup/passphrase".into(),
        last_run_at: None,
        last_status: None,
        last_error: None,
        last_file: None,
    }
}

fn auto_files(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

#[tokio::test]
async fn scheduled_backups_rotate_and_failures_retry_hourly() {
    let Harness { dir: _dir, clock, keys, storage, .. } = Harness::new().await;
    let storage = Arc::new(storage);
    let secrets = Arc::new(MemorySecrets::default());
    let scheduler = BackupScheduler::new(storage.clone(), keys, secrets.clone(), clock.clone(), "outlookrust").with_iterations(10_000);
    let out = tempfile::tempdir().unwrap();

    // Ayar yokken hiçbir şey olmaz; "şimdi yedekle" açık hata verir.
    assert!(scheduler.run_due().await.unwrap().is_none());
    assert!(matches!(scheduler.run_now().await, Err(DomainError::NotFound { .. })));
    // Kısa parola reddedilir ve kasaya yazılmaz.
    assert!(scheduler.configure(schedule(out.path()), Some("kisa")).await.is_err());
    scheduler.configure(schedule(out.path()), Some("çok-gizli-parola")).await.unwrap();
    assert!(!format!("{:?}", storage.read().backup_schedule().await.unwrap()).contains("çok-gizli"));

    // İlk çalışma hemen, sonra 24 saatte bir; en fazla 2 dosya kalır.
    for round in 0..3 {
        let done = scheduler.run_due().await.unwrap().expect("zamanı geldi");
        assert!(done.path.file_name().unwrap().to_string_lossy().starts_with(AUTO_PREFIX));
        assert_eq!(verify_backup(&done.path, "çok-gizli-parola").await.unwrap().blob_count, 0);
        assert_eq!(done.pruned.len(), usize::from(round == 2));
        assert!(scheduler.run_due().await.unwrap().is_none(), "aralık dolmadan ikinci yedek olmamalı");
        clock.advance(24 * HOUR);
    }
    let files = auto_files(out.path());
    assert_eq!(files.len(), 2, "{files:?}");
    assert!(files.iter().all(|f| !f.ends_with(".partial")));
    let state = storage.read().backup_schedule().await.unwrap().unwrap();
    assert_eq!(state.last_status, Some(BackupRunStatus::Ok));
    assert!(state.last_file.unwrap().ends_with(&files[1]));

    // Kasadaki parola silinirse: başarısız sonuç yazılır, bir saat sonra yeniden denenir.
    secrets.0.lock().unwrap().clear();
    assert!(scheduler.run_due().await.is_err());
    let state = storage.read().backup_schedule().await.unwrap().unwrap();
    assert_eq!(state.last_status, Some(BackupRunStatus::Failed));
    assert!(state.last_error.unwrap().contains("kasasında"));
    clock.advance(HOUR / 2);
    assert!(scheduler.run_due().await.unwrap().is_none());
    clock.advance(HOUR / 2);
    assert!(scheduler.run_due().await.is_err(), "bir saat sonra yeniden denenmeli");
    assert_eq!(auto_files(out.path()).len(), 2);
}

#[tokio::test]
async fn turning_automatic_backup_off_needs_no_passphrase_or_folder() {
    let Harness { dir: _dir, clock, keys, storage, .. } = Harness::new().await;
    let storage = Arc::new(storage);
    let scheduler = BackupScheduler::new(storage.clone(), keys, Arc::new(MemorySecrets::default()), clock, "outlookrust");

    // Açık otomatik yedek parolasız kaydedilemez.
    let out = tempfile::tempdir().unwrap();
    assert!(matches!(scheduler.configure(schedule(out.path()), None).await, Err(DomainError::Validation(_))));

    // Kapalı: klasör ve parola olmadan kaydedilir; zamanı hiç gelmez.
    let mut off = schedule(std::path::Path::new(""));
    off.enabled = false;
    off.target_dir = String::new();
    scheduler.configure(off, None).await.unwrap();
    assert!(!storage.read().backup_schedule().await.unwrap().unwrap().enabled);
    assert!(scheduler.run_due().await.unwrap().is_none());
}
