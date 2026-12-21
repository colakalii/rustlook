//! Arama indeksi kayıtları (`search_documents`) ve ek metni çıkarma sonuçları.

use super::{Applied, OpContext, WriteOutcome};
use crate::error::db_err;
use rustlook_core::ids::{AccountId, AttachmentId};
use rustlook_core::model::BlobHash;
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::SqliteConnection;

/// Bir satırın indekslendiği/kaldırıldığı bildirimi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchIndexMark {
    /// `search_documents.doc_kind`.
    pub doc_kind: String,
    /// Varlık kimliği.
    pub entity_id: uuid::Uuid,
    /// İndekslenen `source_rev`.
    pub source_rev: i64,
    /// tantivy commit opstamp'i.
    pub opstamp: u64,
    /// Belge indeksten kaldırıldı.
    pub removed: bool,
}

/// Ek metni çıkarma sonucu (`attachments.text_extract_state`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextExtraction {
    /// `done` + metin blob'u.
    Done(BlobHash),
    /// `unsupported`.
    Unsupported,
    /// `failed`.
    Failed,
}

/// Commit edilmiş satırları işaretler. Yarış güvenliği: yalnız `source_rev`
/// hâlâ aynıysa (indeksleme sürerken içerik değişmediyse) uygulanır.
pub(super) async fn mark_indexed(
    conn: &mut SqliteConnection,
    marks: &[SearchIndexMark],
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let mut changed = 0u64;
    for mark in marks {
        let opstamp = i64::try_from(mark.opstamp).unwrap_or(i64::MAX);
        let result = if mark.removed {
            sqlx::query(
                "DELETE FROM search_documents \
                 WHERE doc_kind = ? AND entity_id = ? AND source_rev = ? AND state = 'deleted'",
            )
            .bind(&mark.doc_kind)
            .bind(mark.entity_id)
            .bind(mark.source_rev)
            .execute(&mut *conn)
            .await
        } else {
            sqlx::query(
                "UPDATE search_documents \
                    SET state = 'indexed', indexed_rev = source_rev, index_opstamp = ?, attempt_count = 0, updated_at = ? \
                  WHERE doc_kind = ? AND entity_id = ? AND source_rev = ? AND state = 'pending'",
            )
            .bind(opstamp)
            .bind(ctx.now)
            .bind(&mark.doc_kind)
            .bind(mark.entity_id)
            .bind(mark.source_rev)
            .execute(&mut *conn)
            .await
        }
        .map_err(db_err("arama kaydı işaretleme"))?;
        changed += result.rows_affected();
    }
    Ok(Applied::new(WriteOutcome::Count(changed), Vec::new()))
}

/// Satırı `failed` yapar ve deneme sayacını artırır. İçerik değişince tetikleyici
/// satırı yeniden `pending` yapar.
pub(super) async fn mark_failed(
    conn: &mut SqliteConnection,
    doc_kind: &str,
    entity_id: uuid::Uuid,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let result = sqlx::query(
        "UPDATE search_documents SET state = 'failed', attempt_count = attempt_count + 1, updated_at = ? \
          WHERE doc_kind = ? AND entity_id = ? AND state = 'pending'",
    )
    .bind(ctx.now)
    .bind(doc_kind)
    .bind(entity_id)
    .execute(&mut *conn)
    .await
    .map_err(db_err("arama hatası işaretleme"))?;
    Ok(Applied::new(WriteOutcome::Count(result.rows_affected()), Vec::new()))
}

/// İndeks yeniden kuruldu: hesabın tüm indekslenmiş/başarısız satırlarını `pending` yapar.
pub(super) async fn reset_account(
    conn: &mut SqliteConnection,
    account_id: AccountId,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let result = sqlx::query(
        "UPDATE search_documents SET state = 'pending', indexed_rev = NULL, index_opstamp = NULL, \
                attempt_count = 0, updated_at = ? \
          WHERE (account_id = ?2 OR (account_id IS NULL AND ?2 = ?3)) AND state IN ('indexed', 'failed')",
    )
    .bind(ctx.now)
    .bind(account_id.as_uuid())
    .bind(uuid::Uuid::nil())
    .execute(&mut *conn)
    .await
    .map_err(db_err("arama indeksini sıfırlama"))?;
    Ok(Applied::new(
        WriteOutcome::Count(result.rows_affected()),
        vec![SystemEvent::SearchDocumentsDirty { account_id: (!account_id.as_uuid().is_nil()).then_some(account_id) }],
    ))
}

/// Ek metni çıkarma sonucunu yazar. `Done` ise `text_blob_hash` değişir ve şema
/// tetikleyicisi ek satırını yeniden indekslemeye işaretler.
pub(super) async fn complete_extraction(
    conn: &mut SqliteConnection,
    attachment_id: AttachmentId,
    result: &TextExtraction,
) -> DomainResult<Applied> {
    let (state, blob) = match result {
        TextExtraction::Done(hash) => ("done", Some(hash.as_bytes().to_vec())),
        TextExtraction::Unsupported => ("unsupported", None),
        TextExtraction::Failed => ("failed", None),
    };
    let account: Option<uuid::Uuid> = sqlx::query_scalar(
        "UPDATE attachments SET text_extract_state = ?, text_blob_hash = ?, revision = revision + 1 \
          WHERE id = ? \
         RETURNING (SELECT account_id FROM messages WHERE messages.id = attachments.message_id)",
    )
    .bind(state)
    .bind(blob)
    .bind(attachment_id.as_uuid())
    .fetch_optional(&mut *conn)
    .await
    .map_err(db_err("ek metni sonucu"))?;
    let Some(account) = account else {
        return Err(DomainError::NotFound { entity: "attachment", id: attachment_id.to_string() });
    };
    let events = match result {
        TextExtraction::Done(_) => vec![SystemEvent::SearchDocumentsDirty { account_id: Some(AccountId::from_uuid(account)) }],
        _ => Vec::new(),
    };
    Ok(Applied::new(WriteOutcome::Done, events))
}
