//! Standart domain hata modeli.
//!
//! Kütüphane crate'lerinin tamamı [`DomainResult`] döndürür. Hata `Clone`'dur:
//! tek yazıcı aktör, başarısız bir grup commit'in hatasını o gruptaki her
//! isteğe ayrı ayrı iletebilmelidir.

use std::io;

/// Tüm alt sistemlerin paylaştığı hata tipi.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DomainError {
    /// İstenen varlık yok.
    #[error("{entity} bulunamadı: {id}")]
    NotFound {
        /// Varlık türü (ör. `"message"`).
        entity: &'static str,
        /// Aranan kimlik.
        id: String,
    },
    /// Girdi geçersiz (kullanıcı veya çağıran hatası).
    #[error("doğrulama hatası: {0}")]
    Validation(String),
    /// Eşzamanlı değişiklik veya eşsizlik ihlali.
    #[error("çatışma: {0}")]
    Conflict(String),
    /// Saklanan veri beklenen biçimde değil (bozulma, bilinmeyen enum değeri, MAC uyuşmazlığı).
    #[error("veri bütünlüğü hatası: {0}")]
    Integrity(String),
    /// Veritabanı hatası.
    #[error("depolama hatası ({context}): {message}")]
    Storage {
        /// Hatanın oluştuğu işlem.
        context: &'static str,
        /// Alttaki hata mesajı.
        message: String,
        /// Yeniden denemenin anlamlı olup olmadığı (ör. `SQLITE_BUSY`).
        transient: bool,
    },
    /// Dosya sistemi hatası.
    #[error("G/Ç hatası ({context}): {kind:?}: {message}")]
    Io {
        /// Hatanın oluştuğu işlem.
        context: &'static str,
        /// `std::io::ErrorKind`.
        kind: io::ErrorKind,
        /// Alttaki hata mesajı.
        message: String,
    },
    /// Şifreleme, imza veya anahtar hatası.
    #[error("kriptografi hatası: {0}")]
    Crypto(String),
    /// Ağ hatası (geçici kabul edilir).
    #[error("ağ hatası: {0}")]
    Network(String),
    /// Kimlik bilgisi eksik veya süresi dolmuş.
    #[error("kimlik doğrulama gerekli: {0}")]
    AuthRequired(String),
    /// İşlem `CancellationToken` ile iptal edildi.
    #[error("işlem iptal edildi")]
    Cancelled,
    /// Hedef bileşen (aktör) kapanmış.
    #[error("bileşen kapatıldı: {0}")]
    Shutdown(&'static str),
    /// Bir arka plan görevi beklenmedik şekilde sonlandı (panik veya iptal).
    #[error("arka plan görevi başarısız ({context}): {message}")]
    TaskFailed {
        /// Görev.
        context: &'static str,
        /// Ayrıntı.
        message: String,
    },
}

/// Tüm alt sistemlerde kullanılan sonuç tipi.
pub type DomainResult<T> = Result<T, DomainError>;

impl DomainError {
    /// `std::io::Error`'u bağlamıyla birlikte sarar.
    #[must_use]
    pub fn io(context: &'static str, error: &io::Error) -> Self {
        Self::Io {
            context,
            kind: error.kind(),
            message: error.to_string(),
        }
    }

    /// Kalıcı (yeniden denenmeyecek) depolama hatası üretir.
    #[must_use]
    pub fn storage(context: &'static str, message: impl Into<String>) -> Self {
        Self::Storage {
            context,
            message: message.into(),
            transient: false,
        }
    }

    /// Yeniden denemenin anlamlı olduğu hatalar (geri çekilme ile).
    #[must_use]
    pub const fn is_transient(&self) -> bool {
        match self {
            Self::Network(_) => true,
            Self::Storage { transient, .. } => *transient,
            Self::Io { kind, .. } => matches!(
                kind,
                io::ErrorKind::Interrupted
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::WouldBlock
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
            ),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_classification() {
        assert!(DomainError::Network("x".into()).is_transient());
        assert!(!DomainError::Validation("x".into()).is_transient());
        let timeout = io::Error::new(io::ErrorKind::TimedOut, "t");
        assert!(DomainError::io("read", &timeout).is_transient());
        let missing = io::Error::new(io::ErrorKind::NotFound, "n");
        assert!(!DomainError::io("read", &missing).is_transient());
    }
}
