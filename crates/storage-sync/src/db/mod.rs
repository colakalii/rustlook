//! SQLite erişimi: bağlantı ayarları, okuma havuzu ve tek yazıcı aktör.
//!
//! Okuma ve yazma bilinçli olarak ayrılmıştır: tüm yazımlar tek bir
//! [`writer::WriterActor`] bağlantısından sırayla geçer, okumalar WAL sayesinde
//! yazıcıyı hiç beklemeden [`read_pool::ReadPool`] üzerinden yapılır. Böylece
//! `SQLITE_BUSY` yapısal olarak oluşmaz.

pub(crate) mod codec;
pub mod ops;
pub mod read_pool;
pub mod account_reads;
mod backup_reads;
mod import_reads;
mod sync_reads;
pub mod writer;

use rustlook_core::config::StorageConfig;
use rustlook_core::secret::Secret;
use rustlook_core::{DomainError, DomainResult};
use zeroize::Zeroizing;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteSynchronous};
use std::path::Path;
use std::time::Duration;

/// SQLCipher ham anahtar ifadesi: `"x'<64 onaltılık>'"`. Ham anahtar PBKDF2'yi
/// atlar (anahtar zaten rastgele 256 bit), açılış hızlı kalır.
pub(crate) fn key_pragma(key: &Secret) -> DomainResult<Zeroizing<String>> {
    if key.len() != 32 {
        return Err(DomainError::Crypto("veritabanı anahtarı 32 bayt olmalı".into()));
    }
    Ok(Zeroizing::new(format!("\"x'{}'\"", hex::encode(key.expose()))))
}

/// Yazıcı ve okuyucuların ortak bağlantı ayarları. `key` pragması sqlx tarafından
/// her bağlantıda **ilk** çalıştırılır (SQLCipher şartı).
pub(crate) fn connect_options(db_path: &Path, config: &StorageConfig, key: &str) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .pragma("key", key.to_owned())
        .filename(db_path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_millis(config.busy_timeout_ms))
        .pragma("temp_store", "MEMORY")
}
