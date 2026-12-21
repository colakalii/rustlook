//! Ölümcül olmayan ayrıştırma sorunları.

use std::fmt;

/// İletinin yine de kullanılabildiği, ama bir kısmının atlandığı veya tahmin
/// edildiği durumlar.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ParseWarning {
    /// Başlık bloğu sınırı aştı; kalan başlıklar gövde sayıldı.
    HeaderBlockTooLarge {
        /// Parça yolu.
        part: String,
    },
    /// Multipart derinlik sınırı; parça tek bir ek olarak ele alındı.
    DepthLimit {
        /// Parça yolu.
        part: String,
    },
    /// Parça sayısı sınırı; sonraki parçalar atlandı.
    PartLimit,
    /// İleti multipart kapanış sınırından önce bitti.
    Truncated,
    /// Tanınmayan karakter seti; windows-1252 varsayıldı.
    UnknownCharset {
        /// Etiket.
        label: String,
    },
    /// TNEF verisi bozuk veya eksik.
    Tnef {
        /// Açıklama.
        detail: String,
    },
}

impl fmt::Display for ParseWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HeaderBlockTooLarge { part } => write!(f, "{part}: başlık bloğu çok büyük"),
            Self::DepthLimit { part } => write!(f, "{part}: multipart derinlik sınırı"),
            Self::PartLimit => f.write_str("parça sayısı sınırı aşıldı"),
            Self::Truncated => f.write_str("ileti kesik (multipart kapanmadı)"),
            Self::UnknownCharset { label } => write!(f, "bilinmeyen karakter seti: {label}"),
            Self::Tnef { detail } => write!(f, "TNEF: {detail}"),
        }
    }
}
