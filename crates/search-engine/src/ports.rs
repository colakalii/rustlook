//! İndeksleyicinin depoya açılan portu.
//!
//! Üretim uygulaması `storage-sync` okuma havuzu ve yazıcı aktörü üzerinden
//! `search_documents` tablosunu kullanır; testlerde bellek içi sahte uygulama vardır.

use crate::document::{DocKind, ItemDocument, MessageDocument};
use rustlook_core::DomainResult;
use rustlook_core::ids::{AccountId, MessageId};
use rustlook_core::ports::BoxedAsyncRead;
use uuid::Uuid;

/// `search_documents` satırının anahtarı.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DocRef {
    /// Tür.
    pub kind: DocKind,
    /// Varlık kimliği.
    pub id: Uuid,
}

/// İndekslenmeyi bekleyen satır.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingDoc {
    /// Satır.
    pub doc: DocRef,
    /// Okunduğu andaki `source_rev`.
    pub source_rev: i64,
    /// Varlık silindi (`state = 'deleted'`).
    pub deleted: bool,
}

/// Gövde kaynağı.
pub enum BodySource {
    /// Düz metin blob'u.
    Text(BoxedAsyncRead),
    /// Yalnız HTML gövde var (etiketler atılarak indekslenir).
    Html(BoxedAsyncRead),
    /// Gövde henüz indirilmedi.
    None,
}

impl std::fmt::Debug for BodySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Text(_) => "Text(..)",
            Self::Html(_) => "Html(..)",
            Self::None => "None",
        })
    }
}

/// İndekslenmek üzere yüklenmiş e-posta.
pub struct LoadedMessage {
    /// E-posta (indeks anahtarı).
    pub message_id: MessageId,
    /// Üstveri alanları (`body` ve `attachment_texts` boş gelir; indeksleyici
    /// akışlardan sınırlı okuyarak doldurur).
    pub fields: MessageDocument,
    /// Gövde.
    pub body: BodySource,
    /// Metni çıkarılmış eklerin metin blob'ları.
    pub attachment_texts: Vec<BoxedAsyncRead>,
}

impl std::fmt::Debug for LoadedMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedMessage")
            .field("message_id", &self.message_id)
            .field("fields", &self.fields)
            .field("body", &self.body)
            .field("attachment_texts", &self.attachment_texts.len())
            .finish()
    }
}

/// İndeks sonucu bildirimi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexMark {
    /// Satır.
    pub doc: DocRef,
    /// İndekslenen `source_rev`.
    pub source_rev: i64,
    /// tantivy commit opstamp'i.
    pub opstamp: u64,
    /// Belge indeksten kaldırıldı (satır silinebilir).
    pub removed: bool,
}

/// İndeksleyicinin gereksinimleri.
///
/// **Sözleşme:** [`Self::mark_indexed`] yalnızca `source_rev` hâlâ aynıysa satırı
/// `indexed` yapmalıdır; indeksleme sürerken içerik değiştiyse satır `pending`
/// kalır ve bir sonraki turda yeniden indekslenir (yarış güvenli).
#[async_trait::async_trait]
pub trait SearchSource: Send + Sync + 'static {
    /// Bekleyen işi olan hesaplar.
    async fn accounts_with_work(&self) -> DomainResult<Vec<AccountId>>;

    /// Hesabın bekleyen satırları (`pending` ve `deleted`), eskiden yeniye.
    async fn pending(&self, account_id: AccountId, limit: u32) -> DomainResult<Vec<PendingDoc>>;

    /// Satırın indekslenecek e-postası. Ek satırı için ait olduğu e-posta döner.
    /// Varlık artık yoksa `None`.
    async fn load_message(&self, doc: DocRef) -> DomainResult<Option<LoadedMessage>>;

    /// Takvim/kişi/görev/not belgesini yükler; kayıt yoksa `None` (silinmiş
    /// sayılır). Öğe desteklemeyen kaynaklar için varsayılan `None`'dur.
    ///
    /// # Errors
    /// Depolama hatası.
    async fn load_item(&self, doc: DocRef) -> DomainResult<Option<ItemDocument>> {
        let _ = doc;
        Ok(None)
    }

    /// Commit edilmiş satırları işaretler.
    async fn mark_indexed(&self, marks: Vec<IndexMark>) -> DomainResult<()>;

    /// Satırın indekslenemediğini kaydeder (deneme sayacı artar).
    async fn mark_failed(&self, doc: DocRef, error: String) -> DomainResult<()>;

    /// Hesabın tüm satırlarını `pending` yapar (indeks yeniden kuruldu).
    async fn reset_account(&self, account_id: AccountId) -> DomainResult<()>;
}
