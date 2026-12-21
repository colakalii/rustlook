//! Ek metni çıkarma işçisi: `attachments.text_extract_state` kuyruğunu işler.
//!
//! Çıkarılan metin şifreli blob olarak saklanır ve `text_blob_hash` güncellenir;
//! şemadaki tetikleyici ilgili `search_documents` satırını `pending` yapar ve
//! indeksleyici e-postayı ek metniyle birlikte yeniden indeksler.

use super::{ExtractLimits, ExtractOutcome, detect, extract_text};
use futures::StreamExt;
use rustlook_core::DomainResult;
use rustlook_core::ids::AttachmentId;
use rustlook_core::model::BlobHash;
use rustlook_core::ports::BoxedAsyncRead;
use std::sync::Arc;

/// Metni çıkarılacak ek.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingExtraction {
    /// Ek.
    pub attachment_id: AttachmentId,
    /// MIME tipi.
    pub content_type: String,
    /// Dosya adı.
    pub filename: Option<String>,
    /// İçerik blob'u.
    pub blob: BlobHash,
    /// Boyut (bayt).
    pub size_bytes: u64,
}

/// Çıkarım sonucu (`text_extract_state` değerleri).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractionResult {
    /// `done`: metin blob'u.
    Done(BlobHash),
    /// `unsupported`: biçim desteklenmiyor veya çok büyük.
    Unsupported,
    /// `failed`: bozuk dosya.
    Failed(String),
}

/// İşçinin depo portu (üretimde `storage-sync`).
#[async_trait::async_trait]
pub trait ExtractionStore: Send + Sync + 'static {
    /// Blob'u indirilmiş, metni henüz çıkarılmamış ekler.
    async fn pending_extractions(&self, limit: u32) -> DomainResult<Vec<PendingExtraction>>;
    /// Blob'u çözülmüş akış olarak açar.
    async fn open_blob(&self, hash: BlobHash) -> DomainResult<BoxedAsyncRead>;
    /// Metni şifreli blob olarak saklar.
    async fn store_text(&self, text: String) -> DomainResult<BlobHash>;
    /// Sonucu kaydeder.
    async fn complete_extraction(&self, attachment_id: AttachmentId, result: ExtractionResult) -> DomainResult<()>;
}

/// İşçi özeti.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtractionReport {
    /// Metni çıkarılan.
    pub done: u64,
    /// Desteklenmeyen / çok büyük.
    pub unsupported: u64,
    /// Bozuk.
    pub failed: u64,
}

/// Ek metni çıkarma işçisi.
pub struct ExtractionWorker {
    store: Arc<dyn ExtractionStore>,
    limits: ExtractLimits,
    parallelism: usize,
}

impl std::fmt::Debug for ExtractionWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtractionWorker").field("limits", &self.limits).field("parallelism", &self.parallelism).finish_non_exhaustive()
    }
}

impl ExtractionWorker {
    /// Yeni işçi; `parallelism` aynı anda ayrıştırılan ek sayısıdır (CPU yoğun).
    #[must_use]
    pub fn new(store: Arc<dyn ExtractionStore>, limits: ExtractLimits, parallelism: usize) -> Self {
        Self { store, limits, parallelism: parallelism.max(1) }
    }

    /// En fazla `limit` eki işler.
    ///
    /// # Errors
    /// Kuyruk okunamaz veya sonuç kaydedilemezse.
    pub async fn run_once(&self, limit: u32) -> DomainResult<ExtractionReport> {
        let pending = self.store.pending_extractions(limit).await?;
        let results: Vec<DomainResult<ExtractionResult>> = futures::stream::iter(pending)
            .map(|item| self.process(item))
            .buffer_unordered(self.parallelism)
            .collect()
            .await;
        let mut report = ExtractionReport::default();
        for result in results {
            match result? {
                ExtractionResult::Done(_) => report.done += 1,
                ExtractionResult::Unsupported => report.unsupported += 1,
                ExtractionResult::Failed(_) => report.failed += 1,
            }
        }
        Ok(report)
    }

    async fn process(&self, item: PendingExtraction) -> DomainResult<ExtractionResult> {
        let format = detect(&item.content_type, item.filename.as_deref());
        let result = match format {
            None => ExtractionResult::Unsupported,
            Some(_) if item.size_bytes > self.limits.max_input_bytes => ExtractionResult::Unsupported,
            Some(format) => {
                let reader = self.store.open_blob(item.blob).await?;
                match extract_text(reader, format, &self.limits).await? {
                    ExtractOutcome::Text(text) => ExtractionResult::Done(self.store.store_text(text).await?),
                    ExtractOutcome::Unsupported | ExtractOutcome::TooLarge => ExtractionResult::Unsupported,
                    ExtractOutcome::Failed(reason) => {
                        tracing::debug!(attachment = %item.attachment_id, %reason, "ek metni çıkarılamadı");
                        ExtractionResult::Failed(reason)
                    }
                }
            }
        };
        self.store.complete_extraction(item.attachment_id, result.clone()).await?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Mem {
        pending: Mutex<Vec<PendingExtraction>>,
        blobs: Mutex<Vec<(BlobHash, Vec<u8>)>>,
        done: Mutex<Vec<(AttachmentId, ExtractionResult)>>,
    }

    fn hash(n: u8) -> BlobHash {
        BlobHash::from_slice(&[n; 32]).unwrap()
    }

    #[async_trait::async_trait]
    impl ExtractionStore for Mem {
        async fn pending_extractions(&self, limit: u32) -> DomainResult<Vec<PendingExtraction>> {
            let mut p = self.pending.lock().unwrap();
            let n = p.len().min(limit as usize);
            Ok(p.drain(..n).collect())
        }
        async fn open_blob(&self, h: BlobHash) -> DomainResult<BoxedAsyncRead> {
            let bytes = self.blobs.lock().unwrap().iter().find(|(k, _)| *k == h).map(|(_, v)| v.clone()).unwrap();
            Ok(Box::pin(std::io::Cursor::new(bytes)))
        }
        async fn store_text(&self, text: String) -> DomainResult<BlobHash> {
            let mut blobs = self.blobs.lock().unwrap();
            let h = hash(200 + u8::try_from(blobs.len()).unwrap());
            blobs.push((h, text.into_bytes()));
            Ok(h)
        }
        async fn complete_extraction(&self, a: AttachmentId, r: ExtractionResult) -> DomainResult<()> {
            self.done.lock().unwrap().push((a, r));
            Ok(())
        }
    }

    #[tokio::test]
    async fn processes_supported_unsupported_and_broken() {
        let mem = Arc::new(Mem::default());
        let items = [
            ("text/plain", Some("not.txt"), b"Toplanti notlari".to_vec()),
            ("image/png", Some("a.png"), vec![0x89, b'P']),
            ("application/octet-stream", Some("bozuk.docx"), b"PK kesik".to_vec()),
        ];
        for (i, (ct, name, bytes)) in items.into_iter().enumerate() {
            let h = hash(u8::try_from(i).unwrap());
            mem.blobs.lock().unwrap().push((h, bytes.clone()));
            mem.pending.lock().unwrap().push(PendingExtraction {
                attachment_id: AttachmentId::new(),
                content_type: ct.into(),
                filename: name.map(str::to_owned),
                blob: h,
                size_bytes: bytes.len() as u64,
            });
        }
        let worker = ExtractionWorker::new(mem.clone(), ExtractLimits::default(), 2);
        let report = worker.run_once(10).await.unwrap();
        assert_eq!(report, ExtractionReport { done: 1, unsupported: 1, failed: 1 });
        let text_hash = mem.done.lock().unwrap().iter().find_map(|(_, r)| match r {
            ExtractionResult::Done(h) => Some(*h),
            _ => None,
        });
        let stored = mem.blobs.lock().unwrap().iter().find(|(k, _)| Some(*k) == text_hash).map(|(_, v)| v.clone());
        assert_eq!(stored.as_deref(), Some(&b"Toplanti notlari"[..]));
        assert_eq!(worker.run_once(10).await.unwrap(), ExtractionReport::default());
    }
}
