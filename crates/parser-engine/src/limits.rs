//! Ayrıştırma sınırları.

/// Kötü niyetli veya bozuk girdilere karşı üst sınırlar.
///
/// Sınır aşımı ölümcül değildir: ilgili kısım atlanır ve bir
/// [`ParseWarning`](crate::ParseWarning) üretilir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseLimits {
    /// Tek bir başlık bloğunun en büyük boyutu (bayt).
    pub max_header_block: usize,
    /// En derin multipart iç içeliği.
    pub max_depth: usize,
    /// İletideki en fazla yaprak parça.
    pub max_parts: usize,
    /// Önizleme metninin en fazla karakteri.
    pub snippet_chars: usize,
    /// Belleğe alınan tek bir TNEF özniteliğinin (MAPI özellik bloğu, gövde) en büyük
    /// boyutu. Ek içerikleri bu sınıra tabi değildir; her zaman akışla aktarılır.
    pub tnef_max_buffered_attribute: usize,
    /// Açılmış RTF gövdesinin en büyük boyutu.
    pub max_rtf_bytes: usize,
}

impl Default for ParseLimits {
    fn default() -> Self {
        Self {
            max_header_block: 256 * 1024,
            max_depth: 16,
            max_parts: 1_000,
            snippet_chars: 200,
            tnef_max_buffered_attribute: 16 * 1024 * 1024,
            max_rtf_bytes: 16 * 1024 * 1024,
        }
    }
}
