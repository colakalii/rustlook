//! # security-vault
//!
//! Güvenlik katmanı:
//!
//! - [`secrets`]: [`rustlook_core::secret::SecretStore`] uygulamaları: işletim sistemi
//!   kasası (Windows Credential Manager, macOS Keychain, Linux Secret Service) ve
//!   testler için bellek içi kasa,
//! - [`keys`]: blob şifreleme anahtarlarının üretimi, türetilmesi (HKDF-SHA-256),
//!   kasada saklanması ve döndürülmesi ([`rustlook_core::ports::KeyProvider`] uygulaması),
//! - [`html`]: e-posta HTML'i için sıfır güven temizleyici: betik/stil/form temizliği,
//!   harici kaynak engelleme, takip pikseli ayıklama ve `cid:` görsellerinin güvenli
//!   iç adreslere çevrilmesi.
//!
//! - [`crypto`]: S/MIME ve OpenPGP imza/şifreleme, MIME sarmalayıcıları.

pub mod crypto;
pub mod html;
pub mod keys;
pub mod secrets;
