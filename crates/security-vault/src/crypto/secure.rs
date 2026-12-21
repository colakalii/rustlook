//! Üst düzey güvenli e-posta: gelen iletiyi açma ve giden iletiyi koruma.

use super::mime::{self, SecureKind};
use super::pgp::{self, PgpPublicKey, PgpSecretKey, PgpSignatureReport};
use super::smime::{self, KeyTransport, SignerReport, SmimeCertificate, SmimeIdentity};
use super::MAX_SECURE_BYTES;
use rustlook_core::{DomainError, DomainResult};
use zeroize::Zeroizing;

/// En fazla iç içe güvenlik katmanı (imza içinde şifre içinde imza …).
const MAX_LAYERS: usize = 4;

/// Açma için anahtarlar.
#[derive(Debug, Default)]
pub struct OpenKeys<'a> {
    /// S/MIME kimlikleri (çözme).
    pub smime_identities: &'a [SmimeIdentity],
    /// Güvenilen S/MIME kökleri.
    pub smime_anchors: &'a [SmimeCertificate],
    /// PGP gizli anahtarları ve parolaları.
    pub pgp_secret: &'a [(PgpSecretKey, Zeroizing<String>)],
    /// Bilinen PGP açık anahtarları (doğrulama).
    pub pgp_public: &'a [PgpPublicKey],
    /// Şimdiki zaman (Unix ms).
    pub now_ms: i64,
}

/// Bir imzanın sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureInfo {
    /// S/MIME imzacısı.
    Smime(Box<SignerReport>),
    /// PGP imzası.
    Pgp(PgpSignatureReport),
}

impl SignatureInfo {
    /// İmza geçerli mi.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Smime(r) => r.signature_valid,
            Self::Pgp(r) => r.valid,
        }
    }

    /// İmzacı adresi `address` ile eşleşiyor mu (Kimden sahteciliği denetimi).
    #[must_use]
    pub fn signer_matches(&self, address: &str) -> bool {
        let address = address.trim().to_lowercase();
        match self {
            Self::Smime(r) => r.certificate.as_ref().is_some_and(|c| c.email_addresses().contains(&address)),
            Self::Pgp(r) => r.signer_emails.contains(&address),
        }
    }
}

/// Açılmış ileti.
#[derive(Debug)]
pub struct Opened {
    /// En içteki korumasız MIME varlığı (ayrıştırıcıya verilir).
    pub entity: Zeroizing<Vec<u8>>,
    /// Herhangi bir katman şifreli miydi.
    pub encrypted: bool,
    /// Tüm katmanlardaki imzalar (dıştan içe).
    pub signatures: Vec<SignatureInfo>,
}

/// İletiyi açar: şifreli katmanları çözer, imzaları doğrular, en içteki
/// varlığı döndürür. Korumasız ileti olduğu gibi döner.
///
/// # Errors
/// İleti çok büyükse, çözülemiyorsa veya yapı bozuksa. Geçersiz imza hata
/// değildir; [`Opened::signatures`]'ta raporlanır.
pub fn open(entity: &[u8], keys: &OpenKeys<'_>) -> DomainResult<Opened> {
    if entity.len() > MAX_SECURE_BYTES {
        return Err(DomainError::Validation("güvenli ileti 64 MB sınırını aşıyor".into()));
    }
    let mut current = Zeroizing::new(entity.to_vec());
    let mut opened = Opened { entity: Zeroizing::new(Vec::new()), encrypted: false, signatures: Vec::new() };
    for _ in 0..MAX_LAYERS {
        let next: Zeroizing<Vec<u8>> = match mime::classify(&current) {
            SecureKind::Plain => break,
            SecureKind::SmimeSigned => {
                let parts = mime::split_signed(&current)?;
                // Taşıma sırasında CRLF → LF dönüşmüş olabilir: önce kanonik biçim.
                let canonical = mime::canonicalize(parts.signed);
                let mut verified = smime::verify(&parts.signature, Some(&canonical), keys.smime_anchors, keys.now_ms)?;
                if !verified.all_valid() && canonical.as_slice() != parts.signed {
                    let raw = smime::verify(&parts.signature, Some(parts.signed), keys.smime_anchors, keys.now_ms)?;
                    if raw.all_valid() {
                        verified = raw;
                    }
                }
                opened.signatures.extend(verified.signers.into_iter().map(|s| SignatureInfo::Smime(Box::new(s))));
                Zeroizing::new(parts.signed.to_vec())
            }
            SecureKind::SmimeOpaqueSigned => {
                let verified = smime::verify(&mime::pkcs7_payload(&current)?, None, keys.smime_anchors, keys.now_ms)?;
                opened.signatures.extend(verified.signers.into_iter().map(|s| SignatureInfo::Smime(Box::new(s))));
                Zeroizing::new(verified.content)
            }
            SecureKind::SmimeEnveloped => {
                let der = mime::pkcs7_payload(&current)?;
                let plain = keys
                    .smime_identities
                    .iter()
                    .find_map(|identity| smime::decrypt(&der, identity).ok())
                    .ok_or_else(|| DomainError::Validation("S/MIME iletisi hiçbir kimlikle çözülemedi".into()))?;
                opened.encrypted = true;
                plain
            }
            SecureKind::PgpSigned => {
                let parts = mime::split_signed(&current)?;
                let canonical = mime::canonicalize(parts.signed);
                let mut report = pgp::verify_detached(&parts.signature, &canonical, keys.pgp_public)?;
                if !report.valid && canonical.as_slice() != parts.signed {
                    let raw = pgp::verify_detached(&parts.signature, parts.signed, keys.pgp_public)?;
                    if raw.valid {
                        report = raw;
                    }
                }
                opened.signatures.push(SignatureInfo::Pgp(report));
                Zeroizing::new(parts.signed.to_vec())
            }
            SecureKind::PgpEncrypted => {
                let payload = mime::pgp_encrypted_payload(&current)?;
                let decrypted = keys
                    .pgp_secret
                    .iter()
                    .find_map(|(key, passphrase)| pgp::decrypt(&payload, key, passphrase, keys.pgp_public).ok())
                    .ok_or_else(|| DomainError::Validation("PGP iletisi hiçbir anahtarla çözülemedi".into()))?;
                opened.encrypted = true;
                opened.signatures.extend(decrypted.signature.map(SignatureInfo::Pgp));
                decrypted.data
            }
        };
        current = next;
    }
    opened.entity = current;
    Ok(opened)
}

/// Giden ileti koruması.
#[derive(Debug)]
pub enum Protection<'a> {
    /// S/MIME: isteğe bağlı imza, isteğe bağlı şifreleme (kendi sertifikanızı
    /// alıcılara ekleyin).
    Smime {
        /// İmzalayan kimlik.
        sign: Option<&'a SmimeIdentity>,
        /// Alıcı sertifikaları.
        encrypt_to: &'a [SmimeCertificate],
        /// Anahtar taşıma.
        transport: KeyTransport,
    },
    /// PGP/MIME: isteğe bağlı imza (anahtar + parola), isteğe bağlı şifreleme.
    Pgp {
        /// İmzalayan anahtar ve parolası.
        sign: Option<(&'a PgpSecretKey, &'a str)>,
        /// Alıcı açık anahtarları.
        encrypt_to: &'a [PgpPublicKey],
    },
}

/// Varlığı korur: önce imzalar (ayrık, `multipart/signed`), sonra şifreler.
/// Çıktı `Content-Type` başlığıyla başlayan yeni varlıktır.
///
/// # Errors
/// Anahtar hatası veya ileti çok büyükse.
pub fn protect(entity: &[u8], protection: &Protection<'_>, now_ms: i64) -> DomainResult<Vec<u8>> {
    if entity.len() > MAX_SECURE_BYTES {
        return Err(DomainError::Validation("güvenli ileti 64 MB sınırını aşıyor".into()));
    }
    let canonical = mime::canonicalize(entity);
    match protection {
        Protection::Smime { sign, encrypt_to, transport } => {
            let signed = match sign {
                Some(identity) => {
                    let signature = smime::sign(identity, &canonical, true, now_ms)?;
                    mime::build_signed(&canonical, &signature, false, identity.micalg())
                }
                None => canonical,
            };
            if encrypt_to.is_empty() {
                return Ok(signed);
            }
            Ok(mime::build_pkcs7(&smime::encrypt(&signed, encrypt_to, *transport)?, "enveloped-data"))
        }
        Protection::Pgp { sign, encrypt_to } => {
            let signed = match sign {
                Some((key, passphrase)) => {
                    let signature = pgp::sign_detached(key, passphrase, &canonical)?;
                    mime::build_signed(&canonical, signature.as_bytes(), true, "sha-256")
                }
                None => canonical,
            };
            if encrypt_to.is_empty() {
                return Ok(signed);
            }
            Ok(mime::build_pgp_encrypted(&pgp::encrypt(&signed, encrypt_to)?))
        }
    }
}
