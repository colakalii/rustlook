//! Uçtan uca e-posta kriptografisi: S/MIME ve OpenPGP.
//!
//! - [`smime`]: CMS imza/şifreleme (X.509 sertifikaları).
//! - [`pgp`]: OpenPGP imza/şifreleme (rPGP).
//! - [`mime`]: `multipart/signed`, `application/pkcs7-mime` ve
//!   `multipart/encrypted` sarmalayıcılarının ayrıştırılması ve üretimi.
//! - [`secure`]: gelen iletiyi açma (çözme + imza doğrulama, iç içe katmanlar)
//!   ve giden iletiyi koruma.
//!
//! Kriptografik işlemler iletinin tamamına ihtiyaç duyar; bu yüzden girdi
//! [`MAX_SECURE_BYTES`] ile sınırlıdır ve CPU yoğun olduğu için çağıranlar
//! bu işlevleri `spawn_blocking` içinde çalıştırmalıdır.

pub mod mime;
pub mod pgp;
pub mod secure;
pub mod smime;

/// Kriptografik işleme sokulacak en büyük ileti.
pub const MAX_SECURE_BYTES: usize = 64 * 1024 * 1024;
