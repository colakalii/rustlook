//! İşletim sistemi kasası (`keyring-core` + platform deposu).
//!
//! Platform çağrıları engelleyicidir (D-Bus, Keychain, Win32), bu yüzden her
//! işlem `spawn_blocking` içinde yapılır; Tokio işçileri hiç beklemez.

use keyring_core::{CredentialStore, Entry, Error as KeyringError};
use outlook_core::secret::{Secret, SecretKey, SecretStore};
use outlook_core::{DomainError, DomainResult};
use std::fmt;
use std::sync::Arc;
use zeroize::Zeroizing;

/// İşletim sistemi kasasına yazan [`SecretStore`].
#[derive(Clone)]
pub struct KeyringSecretStore {
    store: Arc<CredentialStore>,
}

impl fmt::Debug for KeyringSecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyringSecretStore").finish_non_exhaustive()
    }
}

fn keyring_err(context: &'static str) -> impl FnOnce(KeyringError) -> DomainError {
    move |error| match error {
        KeyringError::NoStorageAccess(inner) => DomainError::Storage {
            context,
            message: format!("kasaya erişilemiyor (kilitli olabilir): {inner}"),
            transient: true,
        },
        KeyringError::Ambiguous(items) => {
            DomainError::Integrity(format!("{context}: girdi {} kayıtla eşleşiyor", items.len()))
        }
        KeyringError::BadEncoding(_) | KeyringError::BadDataFormat(..) | KeyringError::BadStoreFormat(_) => {
            DomainError::Integrity(format!("{context}: kasadaki veri bozuk"))
        }
        KeyringError::TooLong(..) | KeyringError::Invalid(..) => {
            DomainError::Validation(format!("{context}: {error}"))
        }
        other => DomainError::storage(context, other.to_string()),
    }
}

fn join_err(error: tokio::task::JoinError) -> DomainError {
    DomainError::TaskFailed {
        context: "kasa işlemi",
        message: error.to_string(),
    }
}

impl KeyringSecretStore {
    /// Verilen `keyring-core` deposunu kullanır (testlerde `keyring_core::mock::Store`).
    #[must_use]
    pub fn with_store(store: Arc<CredentialStore>) -> Self {
        Self { store }
    }

    /// Çalışılan platformun yerel kasasını açar.
    ///
    /// # Errors
    /// Kasa hizmeti yoksa veya erişilemiyorsa (ör. Linux'ta Secret Service çalışmıyorsa).
    pub async fn platform() -> DomainResult<Self> {
        let store = tokio::task::spawn_blocking(platform_store).await.map_err(join_err)??;
        Ok(Self { store })
    }

    async fn run<T, F>(&self, key: &SecretKey, op: F) -> DomainResult<T>
    where
        T: Send + 'static,
        F: FnOnce(Entry) -> DomainResult<T> + Send + 'static,
    {
        let store = Arc::clone(&self.store);
        let service = key.service().to_owned();
        let name = key.name().to_owned();
        tokio::task::spawn_blocking(move || {
            let entry = Entry::new_in_store(&store, &service, &name).map_err(keyring_err("kasa girdisi"))?;
            op(entry)
        })
        .await
        .map_err(join_err)?
    }
}

#[cfg(target_os = "macos")]
fn platform_store() -> DomainResult<Arc<CredentialStore>> {
    let store: Arc<CredentialStore> =
        apple_native_keyring_store::keychain::Store::new().map_err(keyring_err("macOS Keychain"))?;
    Ok(store)
}

#[cfg(target_os = "windows")]
fn platform_store() -> DomainResult<Arc<CredentialStore>> {
    let store: Arc<CredentialStore> =
        windows_native_keyring_store::Store::new().map_err(keyring_err("Windows Credential Manager"))?;
    Ok(store)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn platform_store() -> DomainResult<Arc<CredentialStore>> {
    let store: Arc<CredentialStore> =
        zbus_secret_service_keyring_store::Store::new().map_err(keyring_err("Secret Service"))?;
    Ok(store)
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))
)))]
fn platform_store() -> DomainResult<Arc<CredentialStore>> {
    Err(DomainError::storage("kasa", "bu platformda işletim sistemi kasası desteklenmiyor"))
}

#[async_trait::async_trait]
impl SecretStore for KeyringSecretStore {
    async fn get(&self, key: &SecretKey) -> DomainResult<Option<Secret>> {
        self.run(key, |entry| match entry.get_secret() {
            Ok(bytes) => Ok(Some(Secret::new(bytes))),
            Err(KeyringError::NoEntry) => Ok(None),
            Err(error) => Err(keyring_err("kasadan okuma")(error)),
        })
        .await
    }

    async fn set(&self, key: &SecretKey, secret: &Secret) -> DomainResult<()> {
        let bytes = Zeroizing::new(secret.expose().to_vec());
        self.run(key, move |entry| entry.set_secret(&bytes).map_err(keyring_err("kasaya yazma")))
            .await
    }

    async fn delete(&self, key: &SecretKey) -> DomainResult<bool> {
        self.run(key, |entry| match entry.delete_credential() {
            Ok(()) => Ok(true),
            Err(KeyringError::NoEntry) => Ok(false),
            Err(error) => Err(keyring_err("kasadan silme")(error)),
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn missing_entry_is_none_and_delete_is_false() -> DomainResult<()> {
        let mock = keyring_core::mock::Store::new().map_err(keyring_err("mock"))?;
        let store = KeyringSecretStore::with_store(mock);
        let key = SecretKey::new("outlookrust-test", "missing")?;
        assert!(store.get(&key).await?.is_none());
        assert!(!store.delete(&key).await?);
        Ok(())
    }

    #[test]
    fn errors_are_mapped_with_context() {
        let error = keyring_err("x")(KeyringError::TooLong("user".into(), 255));
        assert!(matches!(error, DomainError::Validation(_)));
        let error = keyring_err("x")(KeyringError::BadEncoding(vec![0xff]));
        assert!(matches!(error, DomainError::Integrity(_)));
    }
}
