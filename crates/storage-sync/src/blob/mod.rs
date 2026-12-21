//! İçerik adreslenebilir, sıkıştırılmış ve şifreli, akış tabanlı blob deposu.
//!
//! Dosya biçimi (`format`):
//!
//! ```text
//! "OLRB" | sürüm(1) | key_id_len(1) | key_id | nonce_prefix(8)
//! ( u32_be(ct_len) | AES-256-GCM(zstd parçası) )*   -- 64 KiB düz metin parçaları
//! ```
//!
//! * Adres: düz metnin HMAC-SHA-256 özeti (yerel anahtarla; dosya adından içerik tahmin edilemez).
//! * Her parçanın nonce'u `nonce_prefix || sayaç`, AAD'si `sayaç || son_mu`dur: parçaların
//!   yer değiştirmesi, çoğaltılması veya sondan kesilmesi şifre çözmede yakalanır.
//! * Okuma sonunda HMAC yeniden hesaplanır: içerik adresle eşleşmezse akış hata ile biter.
//! * Şifreli hâli küçük olan blob'lar (çoğu e-posta) ayrı dosya yerine tek bir
//!   SQLite paket dosyasında (`pack.sqlite`) aynı biçimle tutulur; binlerce küçük
//!   dosya oluşmaz. Büyükler `objects/` altında dosya olarak kalır.
//! * Tüm CPU ve disk işi `spawn_blocking` içinde yapılır; bellekte en fazla birkaç parça tutulur.

pub(crate) mod format;
pub(crate) mod store;

pub use store::{BlobReader, BlobStore, DEFAULT_INLINE_MAX, PACK_FILE, StoredBlob};
