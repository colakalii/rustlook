//! Senkronizasyon ilerleme bildirimi (UI'daki "Gönder/Al ilerlemesi").

use std::sync::Arc;

/// Bir klasörün indirme ilerlemesi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncProgress {
    /// Klasörün görünen adı.
    pub folder: String,
    /// Bu turda indirilen.
    pub done: u64,
    /// Bu turda indirilecek toplam.
    pub total: u64,
    /// Bu turdan sonra hâlâ indirilecek eski ileti (geri doldurma).
    pub remaining: u64,
}

/// İlerleme alıcısı.
pub type ProgressSink = Arc<dyn Fn(SyncProgress) + Send + Sync>;
