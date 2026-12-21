//! S/MIME (RFC 8551): CMS imza ve şifreleme.
//!
//! Kriptografik işlemler aws-lc-rs ile yapılır; ASN.1 yapıları `cms` ve
//! `x509-cert` ile kodlanır. Desteklenenler: RSA (PKCS#1 v1.5) ve ECDSA
//! P-256/P-384 imzaları; SHA-1 (yalnız doğrulama), SHA-256/384/512;
//! RSA anahtar taşıma (PKCS#1 v1.5 veya OAEP) ile AES-128/192/256-CBC.
//! ECDH anahtar anlaşması ve 3DES desteklenmez (açıkça raporlanır).

mod certs;
mod envelope;
mod oid;
mod signed;
mod verify_raw;

pub use certs::{SmimeCertificate, Trust, build_chain};
pub use envelope::{KeyTransport, decrypt, encrypt};
pub use signed::{SignerReport, VerifiedSignedData, sign, verify};

use rustlook_core::DomainResult;
use zeroize::Zeroizing;

/// İmzalama/çözme kimliği: sertifika, PKCS#8 özel anahtar ve isteğe bağlı
/// ara sertifikalar.
pub struct SmimeIdentity {
    /// Kullanıcı sertifikası.
    pub certificate: SmimeCertificate,
    /// İmzalı iletilere eklenecek ara sertifikalar.
    pub chain: Vec<SmimeCertificate>,
    key: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for SmimeIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmimeIdentity").field("subject", &self.certificate.subject()).finish_non_exhaustive()
    }
}

impl SmimeIdentity {
    /// Sertifika ve PKCS#8 DER özel anahtardan. Anahtarın sertifikayla
    /// eşleştiği imzalamada denetlenir.
    ///
    /// # Errors
    /// Anahtar PKCS#8 RSA/ECDSA değilse.
    pub fn new(certificate: SmimeCertificate, chain: Vec<SmimeCertificate>, pkcs8: Vec<u8>) -> DomainResult<Self> {
        verify_raw::SigningKey::from_pkcs8(&pkcs8)?;
        Ok(Self { certificate, chain, key: Zeroizing::new(pkcs8) })
    }

    pub(crate) fn private_key_pkcs8(&self) -> &[u8] {
        &self.key
    }

    /// İmzalamada kullanılacak özet (`micalg`).
    #[must_use]
    pub fn micalg(&self) -> &'static str {
        match verify_raw::SigningKey::from_pkcs8(&self.key).map(|k| k.algorithm()) {
            Ok(verify_raw::SignatureAlgorithm::Rsa(d) | verify_raw::SignatureAlgorithm::Ecdsa(d)) => d.micalg(),
            Err(_) => "sha-256",
        }
    }
}
