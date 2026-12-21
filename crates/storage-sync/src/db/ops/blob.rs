//! Blob kayıtları ve iki aşamalı çöp toplama.
//!
//! Yarış güvenliği: dosya silme de yazıcı aktörün içinde yapılır, böylece
//! `RegisterBlob` ile aynı anda çalışamaz. `RegisterBlob` dosyanın diskte
//! olduğunu yazıcı içinde doğrular; GC'nin hemen önce sildiği bir içerik
//! kaydedilmeye çalışılırsa [`DomainError::Conflict`] döner ve çağıran yeniden yazar.

use super::{Applied, OpContext, WriteOutcome};
use crate::db::codec::{get, to_i64};
use crate::error::db_err;
use rustlook_core::model::{BlobHash, BlobRef};
use rustlook_core::{DomainError, DomainResult};
use sqlx::SqliteConnection;

pub(super) async fn register(conn: &mut SqliteConnection, blob: &BlobRef, ctx: &OpContext) -> DomainResult<Applied> {
    if !ctx.blobs.contains(&blob.hash).await? {
        return Err(DomainError::Conflict(format!(
            "blob dosyası diskte yok (GC ile yarış olabilir), yeniden yazılmalı: {}",
            blob.hash
        )));
    }
    sqlx::query(
        "INSERT INTO blobs (hash, size_plain, size_stored, key_id, mime_type, state, created_at, last_verified_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, 'committed', ?6, ?6) \
         ON CONFLICT (hash) DO UPDATE SET state = 'committed', last_verified_at = excluded.last_verified_at",
    )
    .bind(blob.hash.as_bytes().as_slice())
    .bind(to_i64(blob.size_plain, "size_plain")?)
    .bind(to_i64(blob.size_stored, "size_stored")?)
    .bind(&blob.key_id)
    .bind(blob.mime_type.as_deref())
    .bind(ctx.now)
    .execute(&mut *conn)
    .await
    .map_err(db_err("blob kaydı"))?;
    Ok(Applied::new(WriteOutcome::Done, Vec::new()))
}

/// GC 1. aşama: referanssız blob'ları işaretle. Bir sonraki turda hâlâ
/// referanssızsa silinir; arada yeniden referans alan blob kurtulur.
pub(super) async fn mark_orphans(conn: &mut SqliteConnection) -> DomainResult<Applied> {
    let result = sqlx::query("UPDATE blobs SET state = 'orphan' WHERE hash IN (SELECT hash FROM v_orphan_blobs)")
        .execute(&mut *conn)
        .await
        .map_err(db_err("yetim blob işaretleme"))?;
    Ok(Applied::new(WriteOutcome::Count(result.rows_affected()), Vec::new()))
}

/// GC 2. aşama: işaretli ve hâlâ referanssız blob'ları siler.
pub(super) async fn forget_orphans(conn: &mut SqliteConnection, limit: u32, ctx: &OpContext) -> DomainResult<Applied> {
    // Arada yeniden referans alanları kurtar.
    sqlx::query(
        "UPDATE blobs SET state = 'committed' WHERE state = 'orphan' \
         AND EXISTS (SELECT 1 FROM v_blob_references r WHERE r.hash = blobs.hash)",
    )
    .execute(&mut *conn)
    .await
    .map_err(db_err("blob kurtarma"))?;

    let rows = sqlx::query("SELECT hash FROM blobs WHERE state = 'orphan' LIMIT ?")
        .bind(i64::from(limit))
        .fetch_all(&mut *conn)
        .await
        .map_err(db_err("yetim blob listeleme"))?;
    let mut removed = Vec::with_capacity(rows.len());
    for row in &rows {
        let bytes: Vec<u8> = get(row, "hash")?;
        let hash = BlobHash::from_slice(&bytes)?;
        ctx.blobs.remove(&hash).await?;
        sqlx::query("DELETE FROM blobs WHERE hash = ? AND state = 'orphan'")
            .bind(bytes)
            .execute(&mut *conn)
            .await
            .map_err(db_err("yetim blob silme"))?;
        removed.push(hash);
    }
    Ok(Applied::new(WriteOutcome::Blobs(removed), Vec::new()))
}
