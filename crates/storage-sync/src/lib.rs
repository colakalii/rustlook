//! # storage-sync
//!
//! Çevrimdışı öncelikli depolama katmanı:
//!
//! - [`db::writer`]: tek yazıcı aktör (grup commit, istek başına savepoint, commit sonrası olaylar),
//! - [`db::read_pool`]: salt okunur bağlantı havuzu ve imleçli sayfalama,
//! - [`db::ops`]: yazıcının uyguladığı işlemler (hesap, klasör, e-posta, konuşma, kuyruk, blob, kurtarma),
//! - [`blob`]: zstd + AES-256-GCM + HMAC-SHA-256 akış tabanlı blob deposu,
//! - [`queue`]: çevrimdışı komut kuyruğunun saf kuralları (geri çekilme, birleştirme anahtarları),
//! - [`rustlook_core::ports::MailSyncStore`] uygulaması: protokol motorlarının depo cephesi,
//! - [`RuleDispatcher`] ve [`rules_engine::RuleStore`] uygulaması: kural motorunun depo cephesi,
//! - [`backup`]: parolayla şifrelenmiş tam yedek paketi (oluşturma, doğrulama, geri yükleme),
//! - [`Storage`]: hepsini açan, kurtarmayı çalıştıran ve kapatan cephe.

pub mod backup;
pub mod blob;
pub mod db;
mod error;
pub mod queue;
mod rule_store;
mod storage;
mod sync_store;

pub use rule_store::{DispatchReport, RuleDispatcher};
pub use storage::{BLOB_DIR, DATABASE_FILE, GcReport, Storage};

/// Workspace kökündeki `migrations/` dizininden derleme zamanında gömülen
/// versiyonlu SQLite migrasyonları.
///
/// Yazıcı aktör açılışta bu migrasyonları kendi bağlantısında çalıştırır;
/// okuma havuzu ancak ondan sonra açılır, yani yarım şema hiç görülmez.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");
