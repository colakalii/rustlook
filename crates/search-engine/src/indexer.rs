//! Arka plan indeksleyici: `search_documents` → tantivy.
//!
//! Akış (hesap başına, toplu):
//! 1. [`SearchSource::pending`] ile bekleyen satırları al.
//! 2. Her satır için e-postayı yükle; gövde ve ek metinlerini **sınırlı** oku
//!    ([`DocumentLimits`]); ek satırı ait olduğu e-postayı yeniden indeksletir.
//! 3. Tüm işlemleri tek commit'te uygula (`spawn_blocking`).
//! 4. Commit başarılıysa satırları işaretle.
//!
//! Commit ile işaretleme arasında çökme olursa satırlar `pending` kalır ve
//! yeniden indekslenir; ekleme öncesi aynı anahtar silindiği için sonuç aynıdır
//! (idempotent). Tek bir satırın yüklenememesi toplu işi durdurmaz.

use crate::document::{DocKind, DocumentLimits, bounded_text};
use crate::engine::SearchEngine;
use crate::html_text::html_to_text;
use crate::index::IndexOp;
use crate::ports::{BodySource, DocRef, IndexMark, LoadedMessage, SearchSource};
use rustlook_core::DomainResult;
use rustlook_core::ids::{AccountId, MessageId};
use rustlook_core::ports::BoxedAsyncRead;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// İndeksleyici yapılandırması.
#[derive(Debug, Clone, Copy)]
pub struct IndexerConfig {
    /// Bir commit'teki en fazla satır.
    pub batch_size: u32,
    /// Belge boyut sınırları.
    pub limits: DocumentLimits,
    /// Uyandırma gelmese de kontrol aralığı.
    pub poll_interval: Duration,
}

impl Default for IndexerConfig {
    fn default() -> Self {
        Self { batch_size: 500, limits: DocumentLimits::default(), poll_interval: Duration::from_secs(30) }
    }
}

/// Bir çalıştırmanın özeti.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexReport {
    /// Eklenen/güncellenen belge.
    pub indexed: u64,
    /// Kaldırılan belge.
    pub removed: u64,
    /// Yüklenemeyen satır.
    pub failed: u64,
    /// Yeniden kurulan indeks sayısı.
    pub rebuilt: u64,
}

impl IndexReport {
    fn add(&mut self, other: Self) {
        self.indexed += other.indexed;
        self.removed += other.removed;
        self.failed += other.failed;
        self.rebuilt += other.rebuilt;
    }

    const fn is_empty(&self) -> bool {
        self.indexed == 0 && self.removed == 0 && self.failed == 0
    }
}

/// Arka plan indeksleyici.
#[derive(Clone)]
pub struct Indexer {
    engine: Arc<SearchEngine>,
    source: Arc<dyn SearchSource>,
    config: IndexerConfig,
}

impl std::fmt::Debug for Indexer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Indexer").field("config", &self.config).finish_non_exhaustive()
    }
}

impl Indexer {
    /// Yeni indeksleyici.
    #[must_use]
    pub fn new(engine: Arc<SearchEngine>, source: Arc<dyn SearchSource>, config: IndexerConfig) -> Self {
        Self { engine, source, config }
    }

    /// Hesap indekslerini açar; eksik, bozuk veya şema sürümü eski olanları
    /// boş olarak yeniden oluşturur ve o hesabın tüm satırlarını `pending`
    /// yapar. Uygulama açılışında tüm hesaplar için çağrılmalıdır: bekleyen
    /// iş olmayan bir hesabın kaybolmuş indeksi başka türlü fark edilmez.
    ///
    /// Yeniden kurulan indeks sayısını döndürür.
    ///
    /// # Errors
    /// İndeks açılamaz veya satırlar sıfırlanamazsa.
    pub async fn verify(&self, accounts: &[AccountId]) -> DomainResult<u64> {
        let mut rebuilt = 0;
        for &account_id in accounts {
            if self.engine.account(account_id).await?.take_rebuilt() {
                self.source.reset_account(account_id).await?;
                rebuilt += 1;
            }
        }
        Ok(rebuilt)
    }

    /// Hesabın indeksini siler ve SQLite'tan yeniden kurulmak üzere tüm
    /// satırlarını `pending` yapar; asıl indeksleme sonraki
    /// [`Self::drain`] turlarında olur.
    ///
    /// # Errors
    /// Dizin silinemez veya satırlar sıfırlanamazsa.
    pub async fn rebuild_account(&self, account_id: AccountId) -> DomainResult<()> {
        self.engine.remove_account(account_id).await?;
        self.verify(&[account_id]).await?;
        Ok(())
    }

    /// Hesabın bir toplu işini işler.
    ///
    /// # Errors
    /// Kaynak okunamaz, indeks yazılamaz veya işaretlenemezse (satırlar `pending` kalır).
    pub async fn index_batch(&self, account_id: AccountId) -> DomainResult<IndexReport> {
        let index = self.engine.account(account_id).await?;
        let mut report = IndexReport::default();
        if index.take_rebuilt() {
            self.source.reset_account(account_id).await?;
            report.rebuilt = 1;
        }
        let pending = self.source.pending(account_id, self.config.batch_size).await?;
        let mut ops = Vec::new();
        let mut marks = Vec::new();
        let mut upserted: HashSet<MessageId> = HashSet::new();

        for item in pending {
            let mark = |removed| IndexMark { doc: item.doc, source_rev: item.source_rev, opstamp: 0, removed };
            if item.doc.kind.is_item() {
                if item.deleted {
                    ops.push(IndexOp::DeleteKey(item.doc.id));
                    marks.push(mark(true));
                    report.removed += 1;
                    continue;
                }
                match self.source.load_item(item.doc).await {
                    Ok(Some(doc)) => {
                        ops.push(IndexOp::UpsertItem(item.doc.id, doc));
                        marks.push(mark(false));
                        report.indexed += 1;
                    }
                    Ok(None) => {
                        ops.push(IndexOp::DeleteKey(item.doc.id));
                        marks.push(mark(true));
                        report.removed += 1;
                    }
                    Err(e) => self.fail(item.doc, &e.to_string(), &mut report).await?,
                }
                continue;
            }
            if item.deleted && item.doc.kind == DocKind::Message {
                ops.push(IndexOp::Delete(MessageId::from_uuid(item.doc.id)));
                marks.push(mark(true));
                report.removed += 1;
                continue;
            }
            match self.source.load_message(item.doc).await {
                Ok(Some(loaded)) => {
                    let id = loaded.message_id;
                    if upserted.insert(id) {
                        match self.build(loaded).await {
                            Ok(doc) => {
                                ops.push(IndexOp::Upsert(id, doc));
                                report.indexed += 1;
                            }
                            Err(e) => {
                                upserted.remove(&id);
                                self.fail(item.doc, &e.to_string(), &mut report).await?;
                                continue;
                            }
                        }
                    }
                    marks.push(mark(item.deleted));
                }
                Ok(None) => {
                    if item.doc.kind == DocKind::Message {
                        ops.push(IndexOp::Delete(MessageId::from_uuid(item.doc.id)));
                    }
                    marks.push(mark(true));
                    report.removed += 1;
                }
                Err(e) => self.fail(item.doc, &e.to_string(), &mut report).await?,
            }
        }

        if marks.is_empty() {
            return Ok(report);
        }
        let opstamp = if ops.is_empty() { 0 } else { self.engine.apply(account_id, ops).await? };
        for mark in &mut marks {
            mark.opstamp = opstamp;
        }
        self.source.mark_indexed(marks).await?;
        Ok(report)
    }

    async fn fail(&self, doc: DocRef, error: &str, report: &mut IndexReport) -> DomainResult<()> {
        tracing::warn!(kind = doc.kind.as_str(), id = %doc.id, %error, "belge indekslenemedi");
        report.failed += 1;
        self.source.mark_failed(doc, error.to_owned()).await
    }

    /// Yüklenen e-postanın gövdesini ve ek metinlerini sınırlı okuyarak belgeyi tamamlar.
    async fn build(&self, loaded: LoadedMessage) -> DomainResult<crate::document::MessageDocument> {
        let limits = self.config.limits;
        let mut doc = loaded.fields;
        doc.body = match loaded.body {
            BodySource::Text(reader) => read_text(reader, limits.max_body_bytes).await?,
            BodySource::Html(reader) => {
                // HTML etiketleri metinden uzundur: iki katını okuyup metni sınırla.
                let html = read_text(reader, limits.max_body_bytes.saturating_mul(2)).await?;
                html_to_text(&html, limits.max_body_bytes)
            }
            BodySource::None => String::new(),
        };
        let mut budget = limits.max_total_attachment_bytes;
        for reader in loaded.attachment_texts {
            if budget == 0 {
                break;
            }
            let text = read_text(reader, limits.max_attachment_text_bytes.min(budget)).await?;
            budget = budget.saturating_sub(text.len());
            doc.attachment_texts.push(text);
        }
        Ok(doc)
    }

    /// Bekleyen işi kalmayana kadar tüm hesapları işler.
    ///
    /// # Errors
    /// Bir hesabın toplu işi başarısız olursa (diğer hesaplar işlenmiş olabilir).
    pub async fn drain(&self) -> DomainResult<IndexReport> {
        let mut total = IndexReport::default();
        loop {
            let accounts = self.source.accounts_with_work().await?;
            let mut round = IndexReport::default();
            for account_id in accounts {
                round.add(self.index_batch(account_id).await?);
            }
            total.add(round);
            if round.is_empty() {
                return Ok(total);
            }
        }
    }

    /// İptal edilene kadar çalışır: `wake` bildirimi (ör. yazıcının commit
    /// olayı) veya yoklama aralığında [`Self::drain`] çağırır. Hatalar
    /// günlüğe yazılır ve bir sonraki turda yeniden denenir.
    pub async fn run(self, wake: Arc<Notify>, cancel: CancellationToken) {
        loop {
            match self.drain().await {
                Ok(report) if !report.is_empty() => tracing::debug!(?report, "arama indeksi güncellendi"),
                Ok(_) => self.engine.release_writers().await,
                Err(e) => tracing::warn!(error = %e, "arama indeksleme turu başarısız"),
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = wake.notified() => {}
                () = tokio::time::sleep(self.config.poll_interval) => {}
            }
        }
    }
}

/// Akıştan en fazla `max` bayt okuyup UTF-8 metne çevirir.
async fn read_text(reader: BoxedAsyncRead, max: usize) -> DomainResult<String> {
    let mut buf = Vec::with_capacity(max.min(64 * 1024));
    let limit = u64::try_from(max).unwrap_or(u64::MAX);
    reader
        .take(limit)
        .read_to_end(&mut buf)
        .await
        .map_err(|e| rustlook_core::DomainError::Io { context: "arama metni okuma", kind: e.kind(), message: e.to_string() })?;
    Ok(bounded_text(&buf, max))
}

#[cfg(test)]
mod tests;
