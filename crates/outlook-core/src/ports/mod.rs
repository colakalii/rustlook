//! Port trait'leri: çekirdeğin dış dünyaya bağımlılıkları.
//!
//! Her dış servis bir trait arkasındadır; üretim uygulamaları ilgili crate'te
//! (ör. `security-vault`), test uygulamaları burada veya testlerde bulunur.
//! Protokol motorlarının depoya erişimi [`MailSyncStore`] üzerindendir; ağ
//! protokollerinin kendi portları (`ImapSession`, `SmtpTransport`) `mail-protocols` içindedir.

mod sync_store;

pub use sync_store::{BoxedAsyncRead, MailSyncStore};

use crate::secret::Secret;
use crate::{DomainError, DomainResult};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use zeroize::Zeroizing;

/// Zaman kaynağı. Testlerde [`ManualClock`] ile deterministik hale gelir.
pub trait Clock: Send + Sync + 'static {
    /// Şu an, UTC Unix epoch milisaniye.
    fn now_ms(&self) -> i64;
}

/// Sistem saati.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }
}

/// Elle ilerletilen saat (testler ve simülasyon).
#[derive(Debug, Default)]
pub struct ManualClock(AtomicI64);

impl ManualClock {
    /// Verilen zamanda başlayan saat.
    #[must_use]
    pub const fn new(start_ms: i64) -> Self {
        Self(AtomicI64::new(start_ms))
    }

    /// Saati ilerletir.
    pub fn advance(&self, delta_ms: i64) {
        self.0.fetch_add(delta_ms, Ordering::SeqCst);
    }

    /// Saati ayarlar.
    pub fn set(&self, now_ms: i64) {
        self.0.store(now_ms, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Blob deposunun anahtar çifti.
///
/// `mac_key` içerik adreslemesi (HMAC-SHA-256) içindir ve uzun ömürlüdür:
/// değişirse aynı içerik farklı adres alır, tekilleştirme kaybolur.
/// `encryption_key` (AES-256-GCM) `key_id` ile döndürülebilir.
pub struct BlobKey {
    key_id: String,
    encryption_key: Zeroizing<[u8; 32]>,
    mac_key: Zeroizing<[u8; 32]>,
}

impl BlobKey {
    /// Yeni anahtar çifti.
    ///
    /// # Errors
    /// `key_id` boşsa veya 255 bayttan uzunsa [`DomainError::Validation`].
    pub fn new(key_id: impl Into<String>, encryption_key: [u8; 32], mac_key: [u8; 32]) -> DomainResult<Self> {
        let key_id = key_id.into();
        if key_id.is_empty() || key_id.len() > 255 {
            return Err(DomainError::Validation("key_id 1..=255 bayt olmalı".into()));
        }
        Ok(Self {
            key_id,
            encryption_key: Zeroizing::new(encryption_key),
            mac_key: Zeroizing::new(mac_key),
        })
    }

    /// Anahtar kimliği (blob dosya başlığına yazılır).
    #[must_use]
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// AES-256-GCM anahtarı.
    #[must_use]
    pub fn encryption_key(&self) -> &[u8; 32] {
        &self.encryption_key
    }

    /// HMAC-SHA-256 içerik adresleme anahtarı.
    #[must_use]
    pub fn mac_key(&self) -> &[u8; 32] {
        &self.mac_key
    }
}

impl fmt::Debug for BlobKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlobKey")
            .field("key_id", &self.key_id)
            .field("encryption_key", &"<gizli>")
            .field("mac_key", &"<gizli>")
            .finish()
    }
}

/// Yerel veri şifreleme anahtarlarının kaynağı (üretimde `security-vault`, işletim
/// sistemi kasası).
#[async_trait::async_trait]
pub trait KeyProvider: Send + Sync + 'static {
    /// Yeni blob'lar için kullanılacak anahtar.
    async fn current_blob_key(&self) -> DomainResult<Arc<BlobKey>>;
    /// Kimliği verilen (belki eski) anahtar.
    async fn blob_key(&self, key_id: &str) -> DomainResult<Arc<BlobKey>>;
    /// SQLCipher veritabanı anahtarı (32 bayt ham anahtar). Blob anahtarlarından
    /// bağımsızdır ve döndürülmez.
    async fn database_key(&self) -> DomainResult<Secret>;
}

/// Tek, sabit anahtarlı sağlayıcı. **Yalnızca test ve geliştirme içindir**; üretimde
/// anahtar `security-vault` tarafından işletim sistemi kasasından yüklenir (Faz 3).
#[derive(Debug, Clone)]
pub struct StaticKeyProvider(Arc<BlobKey>, [u8; 32]);

impl StaticKeyProvider {
    /// Verilen blob anahtarını her istekte döndüren sağlayıcı. Veritabanı anahtarı
    /// olarak blob anahtarının MAC anahtarı kullanılır (yalnızca test/geliştirme).
    #[must_use]
    pub fn new(key: BlobKey) -> Self {
        let database = *key.mac_key();
        Self(Arc::new(key), database)
    }

    /// Ayrı bir veritabanı anahtarıyla.
    #[must_use]
    pub fn with_database_key(key: BlobKey, database_key: [u8; 32]) -> Self {
        Self(Arc::new(key), database_key)
    }
}

#[async_trait::async_trait]
impl KeyProvider for StaticKeyProvider {
    async fn current_blob_key(&self) -> DomainResult<Arc<BlobKey>> {
        Ok(Arc::clone(&self.0))
    }

    async fn blob_key(&self, key_id: &str) -> DomainResult<Arc<BlobKey>> {
        if key_id == self.0.key_id() {
            Ok(Arc::clone(&self.0))
        } else {
            Err(DomainError::Crypto(format!("bilinmeyen anahtar kimliği: {key_id}")))
        }
    }

    async fn database_key(&self) -> DomainResult<Secret> {
        Ok(Secret::new(self.1.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_clock_advances() {
        let clock = ManualClock::new(1_000);
        clock.advance(500);
        assert_eq!(clock.now_ms(), 1_500);
    }

    #[test]
    fn blob_key_debug_hides_secrets() -> DomainResult<()> {
        let key = BlobKey::new("k1", [7; 32], [9; 32])?;
        let printed = format!("{key:?}");
        assert!(printed.contains("<gizli>"));
        assert!(!printed.contains('7'));
        Ok(())
    }
}
