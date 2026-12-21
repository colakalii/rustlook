//! Yapılandırma modelleri.

use std::path::PathBuf;

/// `storage-sync` yapılandırması.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StorageConfig {
    /// Veritabanı ve blob deposunun kök dizini.
    pub data_dir: PathBuf,
    /// Salt okunur bağlantı sayısı.
    pub read_pool_size: u32,
    /// Yazıcı aktör kanalının kapasitesi (backpressure sınırı).
    pub writer_channel_capacity: usize,
    /// Tek işlemde birleştirilecek en fazla istek (grup commit).
    pub writer_max_batch: usize,
    /// `SQLITE_BUSY` için bekleme süresi (ms).
    pub busy_timeout_ms: u64,
    /// Komut kiralama süresi (ms).
    pub command_lease_ms: i64,
    /// zstd sıkıştırma seviyesi (1..=19).
    pub zstd_level: i32,
    /// Şifreli hâli bu boyuta (bayt) kadar olan blob'lar ayrı dosya yerine
    /// tek dosyalık paket veritabanında tutulur. `0`: hep ayrı dosya.
    #[serde(default = "default_blob_inline_max")]
    pub blob_inline_max: u64,
}

const fn default_blob_inline_max() -> u64 {
    1024 * 1024
}

impl StorageConfig {
    /// Varsayılan ayarlarla, verilen dizinde.
    #[must_use]
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            read_pool_size: 4,
            writer_channel_capacity: 1024,
            writer_max_batch: 64,
            busy_timeout_ms: 5_000,
            command_lease_ms: 120_000,
            zstd_level: 3,
            blob_inline_max: default_blob_inline_max(),
        }
    }
}
