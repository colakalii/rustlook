//! Açılışta çökme kurtarma.
//!
//! Süreç yeni başladığına göre hiçbir işçi canlı değildir: tüm `in_flight`
//! komutlar `pending`'e döner (deneme sayısı korunur; komutlar idempotent
//! anahtarla tekrarlanır). `writing` durumunda kalmış blob satırları silinir.
//! `running` kalmış senkronizasyonlar raporlanır; senkronizasyon motoru
//! (Faz 4) bunları checkpoint'ten sürdürür.

use super::{Applied, OpContext, RecoveryReport, WriteOutcome};
use crate::db::codec::get;
use crate::error::db_err;
use rustlook_core::DomainResult;
use rustlook_core::ids::SyncRunId;
use sqlx::SqliteConnection;

pub(super) async fn recover(conn: &mut SqliteConnection, ctx: &OpContext) -> DomainResult<Applied> {
    let released = sqlx::query(
        "UPDATE sync_queue SET state = 'pending', lease_owner = NULL, lease_expires_at = NULL, updated_at = ? \
         WHERE state = 'in_flight'",
    )
    .bind(ctx.now)
    .execute(&mut *conn)
    .await
    .map_err(db_err("kira kurtarma"))?
    .rows_affected();

    let removed_writing_blobs = sqlx::query("DELETE FROM blobs WHERE state = 'writing'")
        .execute(&mut *conn)
        .await
        .map_err(db_err("yarım blob kurtarma"))?
        .rows_affected();

    let rows = sqlx::query("SELECT id FROM sync_runs WHERE state = 'running' ORDER BY started_at")
        .fetch_all(&mut *conn)
        .await
        .map_err(db_err("yarım senkronizasyon arama"))?;
    let interrupted_sync_runs = rows
        .iter()
        .map(|row| get::<uuid::Uuid>(row, "id").map(SyncRunId::from_uuid))
        .collect::<DomainResult<Vec<_>>>()?;

    Ok(Applied::new(
        WriteOutcome::Recovery(RecoveryReport {
            released_leases: released,
            removed_writing_blobs,
            interrupted_sync_runs,
            removed_temp_files: 0,
        }),
        Vec::new(),
    ))
}
