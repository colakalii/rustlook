//! Açılışta bir kez çalışan onarım: önizlemesinde "�" (U+FFFD) bulunan
//! iletileri saklı ham MIME'den yeniden ayrıştırır. 0.4.1'den önceki sürümler
//! UTF-8 bildirip ham Windows baytı (ör. `0xA0` bölünmez boşluk) içeren
//! iletileri katı çözüyordu; yeni çözücü bu baytları windows-1254 olarak okur.

use mail_protocols::ingest::message::{RemoteMeta, parse_stored};
use rustlook_core::DomainResult;
use rustlook_core::ids::MessageId;
use rustlook_core::model::{BlobRef, MessageFlags};
use rustlook_core::ports::MailSyncStore;
use parser_engine::ParseLimits;
use std::sync::Arc;
use storage_sync::Storage;

/// Tek sorguda işlenen ileti sayısı.
const BATCH: u32 = 100;

/// Bozuk önizlemeli iletileri onarır; düzelen ileti sayısını döndürür.
/// Ham iletisi okunamayanlar atlanır (bir sonraki açılışta yeniden denenir).
///
/// # Errors
/// Aday listesi okunamazsa veya yazıcı kapalıysa.
pub async fn repair_broken_snippets(storage: Arc<Storage>, now_ms: i64) -> DomainResult<u64> {
    let store: Arc<dyn MailSyncStore> = Arc::clone(&storage) as Arc<dyn MailSyncStore>;
    let limits = ParseLimits::default();
    let mut after: Option<MessageId> = None;
    let mut fixed = 0_u64;
    loop {
        let batch = storage.read().messages_with_broken_snippet(after, BATCH).await?;
        let Some((last, _)) = batch.last() else { break };
        after = Some(*last);
        for (id, hash) in batch {
            let raw = BlobRef { hash, size_plain: 0, size_stored: 0, key_id: String::new(), mime_type: None };
            let meta = RemoteMeta { uid: 0, flags: MessageFlags::default(), modseq: None, received_at: None, size: 0 };
            let parsed = match parse_stored(&store, &raw, meta, &limits, now_ms).await {
                Ok(parsed) => parsed,
                Err(error) => {
                    tracing::debug!(%error, message = ?id, "önizleme onarımı: ileti ayrıştırılamadı");
                    continue;
                }
            };
            if parsed.snippet.contains('\u{fffd}') {
                continue;
            }
            storage
                .writer()
                .repair_message_body(id, parsed.snippet, parsed.body_text_blob, parsed.body_html_blob)
                .await?;
            fixed += 1;
        }
    }
    Ok(fixed)
}
