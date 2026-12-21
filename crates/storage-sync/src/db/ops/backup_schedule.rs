//! Zamanlanmış yedek ayarı.

use super::{Applied, OpContext, WriteOutcome};
use crate::error::db_err;
use rustlook_core::model::{BackupRunStatus, BackupSchedule};
use rustlook_core::{DomainError, DomainResult};
use sqlx::SqliteConnection;

/// Ayarı yazar (son çalışma bilgisi korunur).
pub(super) async fn save(conn: &mut SqliteConnection, schedule: &BackupSchedule, ctx: &OpContext) -> DomainResult<Applied> {
    if !(1..=8760).contains(&schedule.interval_hours) || !(1..=100).contains(&schedule.keep_count) {
        return Err(DomainError::Validation("yedek aralığı 1–8760 saat, saklanacak yedek 1–100 olmalı".into()));
    }
    if schedule.secret_ref.trim().is_empty() {
        return Err(DomainError::Validation("yedek parola kaydı adı boş olamaz".into()));
    }
    // Kapalı otomatik yedek için klasör gerekmez.
    if schedule.enabled && schedule.target_dir.trim().is_empty() {
        return Err(DomainError::Validation("otomatik yedek için bir yedek klasörü seçin".into()));
    }
    sqlx::query(
        "INSERT INTO backup_schedule (id, enabled, interval_hours, target_dir, keep_count, secret_ref, updated_at) \
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT (id) DO UPDATE SET enabled = excluded.enabled, interval_hours = excluded.interval_hours, \
             target_dir = excluded.target_dir, keep_count = excluded.keep_count, secret_ref = excluded.secret_ref, \
             updated_at = excluded.updated_at",
    )
    .bind(schedule.enabled)
    .bind(i64::from(schedule.interval_hours))
    .bind(schedule.target_dir.trim())
    .bind(i64::from(schedule.keep_count))
    .bind(schedule.secret_ref.trim())
    .bind(ctx.now)
    .execute(&mut *conn)
    .await
    .map_err(db_err("yedek ayarı"))?;
    Ok(Applied::new(WriteOutcome::Done, Vec::new()))
}

/// Çalışma sonucunu yazar.
pub(super) async fn record_run(
    conn: &mut SqliteConnection,
    status: BackupRunStatus,
    file: Option<&str>,
    error: Option<&str>,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let result = sqlx::query(
        "UPDATE backup_schedule SET last_run_at = ?1, last_status = ?2, last_error = ?3, \
             last_file = COALESCE(?4, last_file), updated_at = ?1 WHERE id = 1",
    )
    .bind(ctx.now)
    .bind(status.as_str())
    .bind(error)
    .bind(file)
    .execute(&mut *conn)
    .await
    .map_err(db_err("yedek sonucu"))?;
    if result.rows_affected() == 0 {
        return Err(DomainError::NotFound { entity: "backup_schedule", id: "1".into() });
    }
    Ok(Applied::new(WriteOutcome::Done, Vec::new()))
}
