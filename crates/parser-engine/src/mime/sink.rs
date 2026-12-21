//! Parça içeriklerinin hedefi.
//!
//! Ayrıştırıcı içeriği hiçbir zaman kendisi tutmaz; her parça için sink'ten bir
//! `AsyncWrite` ister, veriyi parça parça yazar ve sonunda sink'in döndürdüğü
//! saklama referansını ([`PartSink::Stored`], ör. blob özeti) kaydeder.
//! Üretimde sink, şifreli blob deposuna akıtan bir bağdaştırıcıdır
//! (`mail-protocols::ingest::BlobSink`); testlerde [`MemorySink`].

use rustlook_core::DomainResult;
use tokio::io::AsyncWrite;

/// Parçanın iletideki rolü.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartRole {
    /// Düz metin gövdesi (UTF-8'e çevrilmiş).
    BodyText,
    /// HTML gövdesi (UTF-8'e çevrilmiş, **temizlenmemiş**).
    BodyHtml,
    /// TNEF'ten açılmış RTF gövdesi (ham RTF baytları).
    BodyRtf,
    /// Ek veya satır içi görsel (aktarım kodlaması çözülmüş ham içerik).
    Attachment,
}

/// Sink'e bildirilen parça bilgisi. TNEF eklerinde dosya adı/tür veriden sonra
/// geldiği için burada geçici olabilir; kesin değerler
/// [`ParsedAttachment`](super::ParsedAttachment)'tadır.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkPart {
    /// Rol.
    pub role: PartRole,
    /// Parça yolu.
    pub path: String,
    /// MIME türü (gövdelerde `text/plain; charset=utf-8` gibi).
    pub content_type: String,
    /// Dosya adı (biliniyorsa).
    pub filename: Option<String>,
}

/// Parça içeriklerinin yazılacağı yer.
#[async_trait::async_trait]
pub trait PartSink: Send {
    /// Parça yazıcısı.
    type Writer: AsyncWrite + Send + Unpin;
    /// Tamamlanan parçanın saklama referansı.
    type Stored: Send;

    /// Yeni parça için yazıcı açar.
    async fn create(&mut self, part: &SinkPart) -> DomainResult<Self::Writer>;

    /// Yazıcıyı kapatır ve saklama referansını döndürür.
    async fn finish(&mut self, writer: Self::Writer) -> DomainResult<Self::Stored>;
}

/// İçeriği bellekte tutan sink. **Yalnızca testler ve küçük iletiler içindir.**
#[derive(Debug, Clone, Copy, Default)]
pub struct MemorySink;

#[async_trait::async_trait]
impl PartSink for MemorySink {
    type Writer = Vec<u8>;
    type Stored = Vec<u8>;

    async fn create(&mut self, _part: &SinkPart) -> DomainResult<Vec<u8>> {
        Ok(Vec::new())
    }

    async fn finish(&mut self, writer: Vec<u8>) -> DomainResult<Vec<u8>> {
        Ok(writer)
    }
}
