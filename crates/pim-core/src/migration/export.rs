//! Yerel verinin standart biçimlere dışa aktarımı.
//!
//! - E-posta: klasör başına `.mbox` (mboxrd) veya ileti başına `.eml`; ham
//!   MIME blob'u şifresi çözülerek akışla yazılır, bellekte tutulmaz.
//! - Takvim/görev/kişi: [`crate::calendar::CalendarService::export_ics`],
//!   [`crate::tasks::TaskService::export_ics`],
//!   [`crate::contacts::ContactService::export_vcf`].
//!
//! Yalnız başlıkları indirilmiş (gövdesi sunucuda duran) iletiler atlanır ve
//! raporda sayılır; uygulama önce gövdeleri indirmeyi önerebilir.

use crate::store::db;
use rustlook_core::ids::{FolderId, MessageId};
use rustlook_core::model::BlobHash;
use rustlook_core::{DomainError, DomainResult};
use parser_engine::export::{MboxWriter, write_eml};
use storage_sync::Storage;
use tokio::io::AsyncWrite;

/// (kimlik, ham blob, gönderen, alınma zamanı).
type ExportRow = (uuid::Uuid, Option<Vec<u8>>, Option<String>, i64);

/// Dışa aktarma raporu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportReport {
    /// Yazılan ileti sayısı.
    pub messages: u64,
    /// Yazılan bayt (ileti içerikleri).
    pub bytes: u64,
    /// Ham MIME'ı yerelde olmadığı için atlanan iletiler.
    pub skipped_no_body: u64,
}

/// Klasördeki iletileri alınma sırasıyla mbox olarak yazar.
///
/// # Errors
/// Depolama veya G/Ç hatası.
pub async fn export_folder_mbox(storage: &Storage, folder: FolderId, out: impl AsyncWrite + Unpin) -> DomainResult<ExportReport> {
    let rows: Vec<ExportRow> = sqlx::query_as(
        "SELECT id, raw_blob_hash, from_address, received_at FROM messages WHERE folder_id = ? ORDER BY received_at, id",
    )
    .bind(folder.as_uuid())
    .fetch_all(storage.read().pool())
    .await
    .map_err(db("dışa aktarılacak iletiler"))?;
    let mut writer = MboxWriter::new(out);
    let mut report = ExportReport::default();
    for (_, hash, from, received_at) in rows {
        let Some(hash) = hash else {
            report.skipped_no_body += 1;
            continue;
        };
        let reader = storage.blobs().open_reader(&BlobHash::from_slice(&hash)?).await?;
        report.bytes += writer.append(reader, from.as_deref(), received_at).await?;
        report.messages += 1;
    }
    writer.finish().await?;
    Ok(report)
}

/// İletiyi `.eml` olarak yazar.
///
/// # Errors
/// İleti yoksa, ham MIME yerelde değilse veya G/Ç hatası.
pub async fn export_message_eml(storage: &Storage, message: MessageId, out: &mut (impl AsyncWrite + Unpin)) -> DomainResult<u64> {
    let hash: Option<Option<Vec<u8>>> = sqlx::query_scalar("SELECT raw_blob_hash FROM messages WHERE id = ?")
        .bind(message.as_uuid())
        .fetch_optional(storage.read().pool())
        .await
        .map_err(db("dışa aktarılacak ileti"))?;
    let Some(hash) = hash else {
        return Err(DomainError::NotFound { entity: "message", id: message.as_uuid().to_string() });
    };
    let Some(hash) = hash else {
        return Err(DomainError::Validation("iletinin gövdesi henüz indirilmemiş".into()));
    };
    let reader = storage.blobs().open_reader(&BlobHash::from_slice(&hash)?).await?;
    write_eml(reader, out).await
}
