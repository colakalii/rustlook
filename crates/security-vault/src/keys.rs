//! Blob şifreleme anahtarlarının yönetimi.
//!
//! Kasada anahtar başına yalnızca 32 baytlık rastgele **ana malzeme** saklanır;
//! şifreleme (AES-256-GCM) ve içerik adresleme (HMAC-SHA-256) anahtarları ondan
//! HKDF-SHA-256 ile, anahtar kimliğine bağlı ayrı `info` değerleriyle türetilir.
//! Böylece iki anahtar hiçbir zaman aynı olmaz ve kasada tek değer tutulur.
//!
//! Kasa düzeni (`service` = uygulama servisi):
//!
//! - `blob-key/current` → geçerli anahtar kimliği (UTF-8),
//! - `blob-key/<kimlik>` → o anahtarın ana malzemesi,
//! - `db-key` → SQLCipher veritabanı anahtarı (32 bayt; döndürülmez).
//!
//! Döndürme yeni anahtarı **önce** yazar, sonra `current`'ı günceller; arada
//! çökülürse yalnızca kullanılmayan bir girdi kalır. Eski anahtarlar okuma için
//! saklanır (eski blob'lar onlarla açılır). Not: içerik adresi HMAC anahtarına
//! bağlı olduğundan döndürmeden sonra aynı içerik yeni bir adres alır; eski ve yeni
//! kopyalar GC ile zamanla tekilleşir.

use aws_lc_rs::hkdf::{HKDF_SHA256, KeyType, Salt};
use rustlook_core::ports::{BlobKey, KeyProvider};
use rustlook_core::secret::{Secret, SecretKey, SecretStore};
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};
use zeroize::Zeroizing;

const CURRENT_NAME: &str = "blob-key/current";
const DATABASE_KEY_NAME: &str = "db-key";
const KEY_PREFIX: &str = "blob-key/";
// Stable cryptographic constant from the project's former working name: changing it
// would make every existing encrypted blob unreadable. Do not rename.
const HKDF_SALT: &[u8] = b"outlookrust/blob-key/v1";
const MASTER_LEN: usize = 32;

struct Len32;

impl KeyType for Len32 {
    fn len(&self) -> usize {
        32
    }
}

fn crypto(context: &'static str) -> impl FnOnce(aws_lc_rs::error::Unspecified) -> DomainError {
    move |_| DomainError::Crypto(format!("{context} başarısız"))
}

/// Ana malzemeden şifreleme ve MAC anahtarlarını türetir.
fn derive(key_id: &str, master: &[u8]) -> DomainResult<BlobKey> {
    let prk = Salt::new(HKDF_SHA256, HKDF_SALT).extract(master);
    let mut encryption = Zeroizing::new([0u8; 32]);
    let mut mac = Zeroizing::new([0u8; 32]);
    for (label, out) in [(b"enc".as_slice(), &mut encryption), (b"mac".as_slice(), &mut mac)] {
        prk.expand(&[label, key_id.as_bytes()], Len32)
            .map_err(crypto("HKDF genişletme"))?
            .fill(out.as_mut_slice())
            .map_err(crypto("HKDF doldurma"))?;
    }
    BlobKey::new(key_id, *encryption, *mac)
}

fn random_bytes<const N: usize>() -> DomainResult<Zeroizing<[u8; N]>> {
    let mut bytes = Zeroizing::new([0u8; N]);
    aws_lc_rs::rand::fill(bytes.as_mut_slice()).map_err(crypto("rastgele üretim"))?;
    Ok(bytes)
}

/// Kasaya dayalı [`KeyProvider`].
pub struct VaultKeyProvider {
    store: Arc<dyn SecretStore>,
    service: String,
    current: RwLock<Arc<BlobKey>>,
    cache: RwLock<HashMap<String, Arc<BlobKey>>>,
    rotation: Mutex<()>,
    database_key: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for VaultKeyProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultKeyProvider").field("service", &self.service).finish_non_exhaustive()
    }
}

impl VaultKeyProvider {
    /// Geçerli anahtarı kasadan yükler; hiç yoksa yenisini üretip kaydeder (ilk açılış).
    ///
    /// # Errors
    /// Kasa erişim hatası veya kasadaki bozuk anahtar.
    pub async fn open(store: Arc<dyn SecretStore>, service: impl Into<String>) -> DomainResult<Self> {
        let service = service.into();
        let current_key = SecretKey::new(service.clone(), CURRENT_NAME)?;
        let current = match store.get(&current_key).await? {
            Some(id) => load(&*store, &service, id.expose_text()?).await?,
            None => create(&*store, &service).await?,
        };
        let database_key = load_or_create_database_key(&*store, &service).await?;
        let mut cache = HashMap::new();
        cache.insert(current.key_id().to_owned(), Arc::clone(&current));
        Ok(Self {
            database_key,
            store,
            service,
            current: RwLock::new(current),
            cache: RwLock::new(cache),
            rotation: Mutex::new(()),
        })
    }

    /// Yeni bir anahtar üretip geçerli yapar; eski anahtarlar okuma için kalır.
    ///
    /// # Errors
    /// Kasa veya rastgele üretim hatası.
    pub async fn rotate(&self) -> DomainResult<Arc<BlobKey>> {
        let _guard = self.rotation.lock().await;
        let key = create(&*self.store, &self.service).await?;
        self.cache.write().await.insert(key.key_id().to_owned(), Arc::clone(&key));
        *self.current.write().await = Arc::clone(&key);
        Ok(key)
    }
}

async fn load_or_create_database_key(store: &dyn SecretStore, service: &str) -> DomainResult<Zeroizing<Vec<u8>>> {
    let name = SecretKey::new(service, DATABASE_KEY_NAME)?;
    if let Some(existing) = store.get(&name).await? {
        if existing.len() != MASTER_LEN {
            return Err(DomainError::Integrity("veritabanı anahtarı bozuk".into()));
        }
        return Ok(Zeroizing::new(existing.expose().to_vec()));
    }
    let fresh = random_bytes::<MASTER_LEN>()?;
    store.set(&name, &Secret::new(fresh.to_vec())).await?;
    tracing::info!("yeni veritabanı anahtarı oluşturuldu");
    Ok(Zeroizing::new(fresh.to_vec()))
}

async fn load(store: &dyn SecretStore, service: &str, key_id: &str) -> DomainResult<Arc<BlobKey>> {
    let name = SecretKey::new(service, format!("{KEY_PREFIX}{key_id}"))?;
    let master = store
        .get(&name)
        .await?
        .ok_or_else(|| DomainError::Crypto(format!("anahtar kasada yok: {key_id}")))?;
    if master.len() != MASTER_LEN {
        return Err(DomainError::Integrity(format!("anahtar malzemesi bozuk: {key_id}")));
    }
    Ok(Arc::new(derive(key_id, master.expose())?))
}

async fn create(store: &dyn SecretStore, service: &str) -> DomainResult<Arc<BlobKey>> {
    let id_bytes = random_bytes::<8>()?;
    let key_id = format!("bk1-{}", hex::encode(*id_bytes));
    let master = random_bytes::<MASTER_LEN>()?;
    let key = Arc::new(derive(&key_id, master.as_slice())?);
    store
        .set(&SecretKey::new(service, format!("{KEY_PREFIX}{key_id}"))?, &Secret::new(master.to_vec()))
        .await?;
    store
        .set(&SecretKey::new(service, CURRENT_NAME)?, &Secret::from_text(&key_id))
        .await?;
    tracing::info!(key_id, "yeni blob anahtarı oluşturuldu");
    Ok(key)
}

#[async_trait::async_trait]
impl KeyProvider for VaultKeyProvider {
    async fn current_blob_key(&self) -> DomainResult<Arc<BlobKey>> {
        Ok(Arc::clone(&*self.current.read().await))
    }

    async fn blob_key(&self, key_id: &str) -> DomainResult<Arc<BlobKey>> {
        if let Some(key) = self.cache.read().await.get(key_id) {
            return Ok(Arc::clone(key));
        }
        let key = load(&*self.store, &self.service, key_id).await?;
        self.cache.write().await.insert(key_id.to_owned(), Arc::clone(&key));
        Ok(key)
    }

    async fn database_key(&self) -> DomainResult<Secret> {
        Ok(Secret::new(self.database_key.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemorySecretStore;

    #[tokio::test]
    async fn first_open_creates_and_reopen_loads_same_key() -> DomainResult<()> {
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
        let first = VaultKeyProvider::open(Arc::clone(&store), "t").await?.current_blob_key().await?;
        let second = VaultKeyProvider::open(Arc::clone(&store), "t").await?.current_blob_key().await?;
        assert_eq!(first.key_id(), second.key_id());
        assert_eq!(first.encryption_key(), second.encryption_key());
        assert_ne!(first.encryption_key(), first.mac_key(), "türetilen anahtarlar ayrı olmalı");
        let db1 = VaultKeyProvider::open(Arc::clone(&store), "t").await?.database_key().await?;
        let db2 = VaultKeyProvider::open(Arc::clone(&store), "t").await?.database_key().await?;
        assert_eq!(db1, db2, "veritabanı anahtarı kalıcı olmalı");
        assert_eq!(db1.len(), 32);
        Ok(())
    }

    #[tokio::test]
    async fn rotation_keeps_old_keys_readable() -> DomainResult<()> {
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
        let provider = VaultKeyProvider::open(Arc::clone(&store), "t").await?;
        let old = provider.current_blob_key().await?;
        let new = provider.rotate().await?;
        assert_ne!(old.key_id(), new.key_id());
        assert_eq!(provider.current_blob_key().await?.key_id(), new.key_id());

        // Yeni süreç: eski anahtar kasadan yüklenebilmeli.
        let reopened = VaultKeyProvider::open(Arc::clone(&store), "t").await?;
        assert_eq!(reopened.current_blob_key().await?.key_id(), new.key_id());
        assert_eq!(reopened.blob_key(old.key_id()).await?.encryption_key(), old.encryption_key());
        assert!(reopened.blob_key("bk1-yok").await.is_err());
        Ok(())
    }

    #[test]
    fn derivation_is_deterministic_and_bound_to_id() -> DomainResult<()> {
        let a = derive("k1", &[1; 32])?;
        let b = derive("k1", &[1; 32])?;
        let c = derive("k2", &[1; 32])?;
        assert_eq!(a.encryption_key(), b.encryption_key());
        assert_ne!(a.encryption_key(), c.encryption_key());
        Ok(())
    }
}
