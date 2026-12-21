//! Yerel veri göçü: PST/OST içe aktarma ve dışa aktarma biçimleri.
//!
//! - [`pst`]: `.pst` dosyasını hedef hesaba **yerel** klasörler olarak aktarır
//!   (`PST: <ad>` kök klasörü altında; sunucuya eşitlenmez). Kişiler, takvim,
//!   görevler ve notlar `PST: <ad>` adlı yeni kapsayıcılara gider. Aktarım
//!   sürdürülebilir ve idempotenttir (`import_runs` / `import_items`).
//! - [`appointments`]: PST randevusunu (tekrar, istisnalar, saat dilimi)
//!   iCalendar modeline çevirir.
//! - [`export`]: klasörü `.mbox` / `.eml` olarak dışa aktarır.

pub mod appointments;
pub mod export;
pub mod pst;

use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Kaynağa bağlı kararlı kimlik: aynı (kaynak, anahtar) her zaman aynı UUID'yi
/// verir; yeniden içe aktarım kayıtları çoğaltmaz, günceller.
#[must_use]
pub fn stable_uuid(namespace: &str, key: &str) -> Uuid {
    let digest = Sha256::new().chain_update(namespace.as_bytes()).chain_update([0]).chain_update(key.as_bytes()).finalize();
    let mut bytes = [0_u8; 16];
    for (slot, byte) in bytes.iter_mut().zip(digest.iter()) {
        *slot = *byte;
    }
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_ids_are_deterministic_and_v8() {
        let a = stable_uuid("pst:abc", "folder:1");
        assert_eq!(a, stable_uuid("pst:abc", "folder:1"));
        assert_ne!(a, stable_uuid("pst:abc", "folder:2"));
        assert_ne!(a, stable_uuid("pst:ab", "cfolder:1"));
        assert_eq!(a.get_version_num(), 8);
    }
}
