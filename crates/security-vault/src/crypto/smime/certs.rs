//! X.509 sertifikaları: ayrıştırma, e-posta adresleri, imza doğrulama ve
//! güven zinciri kurma.

use super::oid;
use super::verify_raw::{verify_signature, SignatureAlgorithm};
use der::{Decode, Encode};
use rustlook_core::{DomainError, DomainResult};
use x509_cert::Certificate;
use x509_cert::ext::pkix::SubjectAltName;
use x509_cert::ext::pkix::constraints::BasicConstraints;
use x509_cert::ext::pkix::name::GeneralName;

/// En uzun güven zinciri.
const MAX_CHAIN: usize = 8;

/// Ayrıştırılmış sertifika ve özgün DER kodlaması.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmimeCertificate {
    pub(crate) cert: Certificate,
    der: Vec<u8>,
}

impl SmimeCertificate {
    /// DER kodlu sertifikadan.
    ///
    /// # Errors
    /// Sertifika bozuksa.
    pub fn from_der(der: &[u8]) -> DomainResult<Self> {
        let cert = Certificate::from_der(der).map_err(|e| invalid(format!("sertifika okunamadı: {e}")))?;
        Ok(Self { cert, der: der.to_vec() })
    }

    /// PEM (`-----BEGIN CERTIFICATE-----`) metninden; birden çok sertifika olabilir.
    ///
    /// # Errors
    /// PEM veya sertifika bozuksa.
    pub fn from_pem_chain(pem: &str) -> DomainResult<Vec<Self>> {
        let certs = Certificate::load_pem_chain(pem.as_bytes()).map_err(|e| invalid(format!("PEM okunamadı: {e}")))?;
        certs.into_iter().map(Self::from_cert).collect()
    }

    pub(crate) fn from_cert(cert: Certificate) -> DomainResult<Self> {
        let der = cert.to_der().map_err(|e| invalid(format!("sertifika kodlanamadı: {e}")))?;
        Ok(Self { cert, der })
    }

    /// DER kodlaması.
    #[must_use]
    pub fn der(&self) -> &[u8] {
        &self.der
    }

    /// Konu (okunabilir RFC 4514 biçimi).
    #[must_use]
    pub fn subject(&self) -> String {
        self.cert.tbs_certificate.subject.to_string()
    }

    /// Yayıncı (okunabilir).
    #[must_use]
    pub fn issuer(&self) -> String {
        self.cert.tbs_certificate.issuer.to_string()
    }

    /// Sertifikadaki e-posta adresleri (SAN `rfc822Name` ve konu `emailAddress`), küçük harf.
    #[must_use]
    pub fn email_addresses(&self) -> Vec<String> {
        let mut out = Vec::new();
        let tbs = &self.cert.tbs_certificate;
        for ext in tbs.extensions.iter().flatten().filter(|e| e.extn_id == oid::EXT_SUBJECT_ALT_NAME) {
            if let Ok(san) = SubjectAltName::from_der(ext.extn_value.as_bytes()) {
                for name in san.0 {
                    if let GeneralName::Rfc822Name(email) = name {
                        out.push(email.as_str().trim().to_lowercase());
                    }
                }
            }
        }
        for rdn in tbs.subject.0.iter() {
            for atv in rdn.0.iter().filter(|a| a.oid == oid::EMAIL_ADDRESS) {
                if let Ok(text) = atv.value.decode_as::<der::asn1::Ia5StringRef<'_>>() {
                    out.push(text.as_str().trim().to_lowercase());
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Geçerlilik aralığı (Unix ms).
    #[must_use]
    pub fn validity_ms(&self) -> (i64, i64) {
        let validity = &self.cert.tbs_certificate.validity;
        let ms = |t: x509_cert::time::Time| i64::try_from(t.to_unix_duration().as_millis()).unwrap_or(i64::MAX);
        (ms(validity.not_before), ms(validity.not_after))
    }

    /// `now_ms` anında geçerli mi.
    #[must_use]
    pub fn is_valid_at(&self, now_ms: i64) -> bool {
        let (from, to) = self.validity_ms();
        from <= now_ms && now_ms <= to
    }

    /// SHA-256 parmak izi (onaltılık).
    #[must_use]
    pub fn fingerprint(&self) -> String {
        hex::encode(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &self.der))
    }

    fn is_ca(&self) -> bool {
        self.cert
            .tbs_certificate
            .extensions
            .iter()
            .flatten()
            .filter(|e| e.extn_id == oid::EXT_BASIC_CONSTRAINTS)
            .any(|e| BasicConstraints::from_der(e.extn_value.as_bytes()).is_ok_and(|b| b.ca))
    }

    fn is_self_issued(&self) -> bool {
        self.cert.tbs_certificate.issuer == self.cert.tbs_certificate.subject
    }

    /// `issuer` bu sertifikayı imzalamış mı.
    pub(crate) fn signed_by(&self, issuer: &Self) -> bool {
        if self.cert.tbs_certificate.issuer != issuer.cert.tbs_certificate.subject {
            return false;
        }
        let Ok(tbs) = self.cert.tbs_certificate.to_der() else { return false };
        let Some(algorithm) = SignatureAlgorithm::from_oids(&self.cert.signature_algorithm.oid, None) else { return false };
        let Some(signature) = self.cert.signature.as_bytes() else { return false };
        verify_signature(issuer, algorithm, &tbs, signature).is_ok()
    }
}

/// Zincir doğrulama sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    /// Güvenilen köke ulaşıldı.
    Trusted,
    /// Zincir kurulamadı veya kök güvenilir değil (imza yine de geçerli olabilir).
    Untrusted(String),
}

/// Sertifikadan güvenilen köklerden birine zincir kurar. Ara sertifikalar
/// iletideki sertifikalardan ve köklerden aranır; her halka imza, geçerlilik
/// süresi ve (ara/köklerde) CA kısıtı açısından denetlenir.
#[must_use]
pub fn build_chain(leaf: &SmimeCertificate, pool: &[SmimeCertificate], anchors: &[SmimeCertificate], now_ms: i64) -> Trust {
    if !leaf.is_valid_at(now_ms) {
        return Trust::Untrusted("sertifikanın süresi dolmuş veya henüz geçerli değil".into());
    }
    let mut current = leaf.clone();
    for _ in 0..MAX_CHAIN {
        if anchors.iter().any(|a| a.der == current.der) {
            return Trust::Trusted;
        }
        if let Some(anchor) = anchors.iter().find(|a| current.signed_by(a)) {
            return if anchor.is_valid_at(now_ms) { Trust::Trusted } else { Trust::Untrusted("kök sertifikanın süresi dolmuş".into()) };
        }
        if current.is_self_issued() {
            return Trust::Untrusted("kendinden imzalı, güvenilen köklerde değil".into());
        }
        let Some(issuer) = pool.iter().find(|c| c.der != current.der && c.is_ca() && current.signed_by(c)) else {
            return Trust::Untrusted("yayıncı sertifikası bulunamadı".into());
        };
        if !issuer.is_valid_at(now_ms) {
            return Trust::Untrusted("ara sertifikanın süresi dolmuş".into());
        }
        current = issuer.clone();
    }
    Trust::Untrusted("zincir çok uzun".into())
}

pub(crate) fn invalid(message: String) -> DomainError {
    DomainError::Validation(message)
}
