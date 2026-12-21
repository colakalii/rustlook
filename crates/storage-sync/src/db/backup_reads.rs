//! Zamanlanmış yedek ayarı okuması.

use super::codec::get;
use super::read_pool::ReadPool;
use crate::error::db_err;
use rustlook_core::model::BackupSchedule;
use rustlook_core::{DomainError, DomainResult};

impl ReadPool {
    /// Zamanlanmış yedek ayarı (hiç kaydedilmediyse `None`).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn backup_schedule(&self) -> DomainResult<Option<BackupSchedule>> {
        let row = sqlx::query(
            "SELECT enabled, interval_hours, target_dir, keep_count, secret_ref, last_run_at, last_status, last_error, \
             last_file FROM backup_schedule WHERE id = 1",
        )
        .fetch_optional(self.pool())
        .await
        .map_err(db_err("yedek ayarı"))?;
        let Some(row) = row else { return Ok(None) };
        let small = |value: i64, what: &str| {
            u32::try_from(value).map_err(|_| DomainError::Integrity(format!("{what} aralık dışı: {value}")))
        };
        Ok(Some(BackupSchedule {
            enabled: get(&row, "enabled")?,
            interval_hours: small(get(&row, "interval_hours")?, "interval_hours")?,
            target_dir: get(&row, "target_dir")?,
            keep_count: small(get(&row, "keep_count")?, "keep_count")?,
            secret_ref: get(&row, "secret_ref")?,
            last_run_at: get(&row, "last_run_at")?,
            last_status: get::<Option<String>>(&row, "last_status")?.map(|s| s.parse()).transpose()?,
            last_error: get(&row, "last_error")?,
            last_file: get(&row, "last_file")?,
        }))
    }
}
