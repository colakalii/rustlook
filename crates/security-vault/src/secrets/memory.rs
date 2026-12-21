//! Bellek içi kasa: testler ve kalıcılık istemeyen geçici oturumlar için.

use rustlook_core::secret::{Secret, SecretKey, SecretStore};
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashMap;
use std::sync::Mutex;
use zeroize::Zeroizing;

/// Süreç ömrü boyunca yaşayan, kalıcı olmayan kasa. Değerler bırakılırken sıfırlanır.
#[derive(Debug, Default)]
pub struct MemorySecretStore {
    entries: Mutex<HashMap<SecretKey, Zeroizing<Vec<u8>>>>,
}

impl MemorySecretStore {
    /// Boş kasa.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Kayıtlı girdi sayısı.
    ///
    /// # Errors
    /// Kilit zehirlenmişse (başka bir iş parçacığı panikle çıktıysa).
    pub fn len(&self) -> DomainResult<usize> {
        Ok(self.lock()?.len())
    }

    /// Kasa boş mu.
    ///
    /// # Errors
    /// Kilit zehirlenmişse.
    pub fn is_empty(&self) -> DomainResult<bool> {
        Ok(self.lock()?.is_empty())
    }

    fn lock(&self) -> DomainResult<std::sync::MutexGuard<'_, HashMap<SecretKey, Zeroizing<Vec<u8>>>>> {
        self.entries
            .lock()
            .map_err(|_| DomainError::Integrity("bellek kasası kilidi zehirlenmiş".into()))
    }
}

#[async_trait::async_trait]
impl SecretStore for MemorySecretStore {
    async fn get(&self, key: &SecretKey) -> DomainResult<Option<Secret>> {
        Ok(self.lock()?.get(key).map(|value| Secret::new(value.to_vec())))
    }

    async fn set(&self, key: &SecretKey, secret: &Secret) -> DomainResult<()> {
        self.lock()?.insert(key.clone(), Zeroizing::new(secret.expose().to_vec()));
        Ok(())
    }

    async fn delete(&self, key: &SecretKey) -> DomainResult<bool> {
        Ok(self.lock()?.remove(key).is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn roundtrip_and_delete() -> DomainResult<()> {
        let store = MemorySecretStore::new();
        let key = SecretKey::new("svc", "a")?;
        assert!(store.get(&key).await?.is_none());
        store.set(&key, &Secret::from_text("x")).await?;
        assert_eq!(store.get(&key).await?, Some(Secret::from_text("x")));
        assert!(store.delete(&key).await?);
        assert!(!store.delete(&key).await?);
        assert!(store.is_empty()?);
        Ok(())
    }
}
