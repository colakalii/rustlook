//! OpenPGP (RFC 4880/9580, rPGP): anahtar içe aktarma, ayrık imza,
//! şifreleme ve çözme. PGP/MIME (RFC 3156) sarmalayıcıları [`super::mime`]'dadır.

use rustlook_core::{DomainError, DomainResult};
use pgp::composed::{
    ArmorOptions, DecryptionOptions, Deserializable, DetachedSignature, Message, MessageBuilder, SignedPublicKey, SignedSecretKey, TheRing,
};
use pgp::crypto::hash::HashAlgorithm;
use pgp::crypto::sym::SymmetricKeyAlgorithm;
use pgp::types::{KeyDetails, Password};
use std::io::Cursor;
use zeroize::Zeroizing;

fn invalid(message: impl Into<String>) -> DomainError {
    DomainError::Validation(message.into())
}

/// Açık anahtar (sertifika).
#[derive(Debug, Clone, PartialEq)]
pub struct PgpPublicKey {
    key: SignedPublicKey,
}

/// Gizli anahtar (parola korumalı olabilir).
#[derive(Debug, Clone, PartialEq)]
pub struct PgpSecretKey {
    key: SignedSecretKey,
}

fn user_emails(users: &[pgp::types::SignedUser]) -> Vec<String> {
    let mut out: Vec<String> = users
        .iter()
        .filter_map(|u| u.id.as_str())
        .filter_map(|id| match (id.rfind('<'), id.rfind('>')) {
            (Some(start), Some(end)) if start < end => id.get(start + 1..end).map(str::to_owned),
            _ => id.contains('@').then(|| id.to_owned()),
        })
        .map(|e| e.trim().to_lowercase())
        .collect();
    out.sort();
    out.dedup();
    out
}

impl PgpPublicKey {
    /// Zırhlı (`-----BEGIN PGP PUBLIC KEY BLOCK-----`) veya ikili metinden
    /// tüm anahtarlar. Öz imzaları geçersiz anahtarlar atlanır.
    ///
    /// # Errors
    /// Hiç geçerli anahtar yoksa.
    pub fn parse_many(data: &[u8]) -> DomainResult<Vec<Self>> {
        let (keys, _) = SignedPublicKey::from_reader_many(Cursor::new(data.to_vec())).map_err(|e| invalid(format!("PGP anahtarı okunamadı: {e}")))?;
        let keys: Vec<Self> = keys.filter_map(Result::ok).filter(|k| k.verify_bindings().is_ok()).map(|key| Self { key }).collect();
        if keys.is_empty() {
            return Err(invalid("geçerli PGP açık anahtarı bulunamadı"));
        }
        Ok(keys)
    }

    /// Parmak izi (onaltılık, büyük harf).
    #[must_use]
    pub fn fingerprint(&self) -> String {
        hex::encode_upper(self.key.fingerprint().as_bytes())
    }

    /// Kullanıcı kimliklerindeki e-posta adresleri.
    #[must_use]
    pub fn emails(&self) -> Vec<String> {
        user_emails(&self.key.details.users)
    }

    /// Zırhlı dışa aktarım.
    ///
    /// # Errors
    /// Kodlama hatası.
    pub fn to_armored(&self) -> DomainResult<String> {
        self.key.to_armored_string(ArmorOptions::default()).map_err(|e| invalid(format!("anahtar yazılamadı: {e}")))
    }

    fn verify(&self, signature: &DetachedSignature, data: &[u8]) -> bool {
        signature.verify(&self.key.primary_key, data).is_ok()
            || self.key.public_subkeys.iter().any(|sub| signature.verify(sub, data).is_ok())
    }
}

impl PgpSecretKey {
    /// Zırhlı veya ikili gizli anahtar.
    ///
    /// # Errors
    /// Anahtar okunamazsa veya öz imzaları geçersizse.
    pub fn parse(data: &[u8]) -> DomainResult<Self> {
        let (key, _) = SignedSecretKey::from_reader_single(Cursor::new(data.to_vec())).map_err(|e| invalid(format!("PGP gizli anahtarı okunamadı: {e}")))?;
        key.verify_bindings().map_err(|e| invalid(format!("PGP gizli anahtarı geçersiz: {e}")))?;
        Ok(Self { key })
    }

    /// Açık anahtarı.
    #[must_use]
    pub fn public_key(&self) -> PgpPublicKey {
        PgpPublicKey { key: SignedPublicKey::from(self.key.clone()) }
    }

    /// Parmak izi.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        hex::encode_upper(self.key.fingerprint().as_bytes())
    }
}

/// İmza doğrulama sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgpSignatureReport {
    /// İmza geçerli mi.
    pub valid: bool,
    /// İmzayı doğrulayan anahtarın parmak izi.
    pub signer_fingerprint: Option<String>,
    /// İmzacının e-posta adresleri.
    pub signer_emails: Vec<String>,
    /// İmza zamanı (Unix ms).
    pub created_ms: Option<i64>,
    /// İmzadaki yayıncı parmak izi/anahtar kimliği (anahtar bilinmiyorsa aramak için).
    pub issuer: Option<String>,
}

fn signature_meta(signature: &pgp::packet::Signature) -> (Option<i64>, Option<String>) {
    let created = signature.created().map(|t| i64::from(t.as_secs()) * 1000);
    let issuer = signature
        .issuer_fingerprint()
        .first()
        .map(|f| hex::encode_upper(f.as_bytes()))
        .or_else(|| signature.issuer_key_id().first().map(|id| hex::encode_upper(id.as_ref())));
    (created, issuer)
}

/// Ayrık imzayı (zırhlı veya ikili) bilinen açık anahtarlarla doğrular.
///
/// # Errors
/// İmza okunamazsa. Bilinmeyen anahtar veya geçersiz imza raporda belirtilir.
pub fn verify_detached(signature: &[u8], data: &[u8], keys: &[PgpPublicKey]) -> DomainResult<PgpSignatureReport> {
    let (signature, _) = DetachedSignature::from_reader_single(Cursor::new(signature.to_vec())).map_err(|e| invalid(format!("PGP imzası okunamadı: {e}")))?;
    let (created_ms, issuer) = signature_meta(&signature.signature);
    let signer = keys.iter().find(|k| k.verify(&signature, data));
    Ok(PgpSignatureReport {
        valid: signer.is_some(),
        signer_fingerprint: signer.map(PgpPublicKey::fingerprint),
        signer_emails: signer.map(PgpPublicKey::emails).unwrap_or_default(),
        created_ms,
        issuer,
    })
}

/// Veriyi ayrık olarak imzalar (zırhlı, SHA-256).
///
/// # Errors
/// Parola yanlışsa veya anahtar imzalayamıyorsa.
pub fn sign_detached(key: &PgpSecretKey, passphrase: &str, data: &[u8]) -> DomainResult<String> {
    let signature = DetachedSignature::sign_binary_data(rand::thread_rng(), &key.key.primary_key, &Password::from(passphrase), HashAlgorithm::Sha256, data)
        .map_err(|e| invalid(format!("PGP imzalama başarısız (parola?): {e}")))?;
    signature.to_armored_string(ArmorOptions::default()).map_err(|e| invalid(format!("imza yazılamadı: {e}")))
}

/// Veriyi alıcılara şifreler (SEIPD v1, AES-256; zırhlı). Gönderilmiş
/// kopyanın okunabilmesi için çağıran kendi açık anahtarını da eklemelidir.
///
/// # Errors
/// Alıcı yoksa veya bir alıcının şifreleme anahtarı yoksa.
pub fn encrypt(data: &[u8], recipients: &[PgpPublicKey]) -> DomainResult<String> {
    if recipients.is_empty() {
        return Err(invalid("şifreleme için en az bir alıcı anahtarı gerekli"));
    }
    let mut rng = rand::thread_rng();
    let mut builder = MessageBuilder::from_bytes("", data.to_vec()).seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
    for recipient in recipients {
        let subkey = recipient.key.public_subkeys.iter().find(|s| s.algorithm().can_encrypt());
        match subkey {
            Some(subkey) => builder.encrypt_to_key(&mut rng, subkey),
            None if recipient.key.primary_key.algorithm().can_encrypt() => builder.encrypt_to_key(&mut rng, &recipient.key.primary_key),
            None => return Err(invalid(format!("{}: şifreleme anahtarı yok", recipient.fingerprint()))),
        }
        .map_err(|e| invalid(format!("şifreleme anahtarı kullanılamadı: {e}")))?;
    }
    builder.to_armored_string(&mut rng, ArmorOptions::default()).map_err(|e| invalid(format!("PGP şifreleme başarısız: {e}")))
}

/// Çözülmüş ileti.
#[derive(Debug)]
pub struct PgpDecrypted {
    /// Düz metin (iç MIME varlığı).
    pub data: Zeroizing<Vec<u8>>,
    /// İleti içinde imza varsa doğrulama sonucu.
    pub signature: Option<PgpSignatureReport>,
}

/// Şifreli iletiyi (zırhlı veya ikili) gizli anahtarla çözer (GnuPG AEAD dahil); içinde imza
/// varsa `verify_keys` ile doğrular.
///
/// # Errors
/// İleti bu anahtara şifrelenmemişse, parola yanlışsa veya veri bozuksa.
pub fn decrypt(data: &[u8], key: &PgpSecretKey, passphrase: &str, verify_keys: &[PgpPublicKey]) -> DomainResult<PgpDecrypted> {
    let (message, _) = Message::from_reader(Cursor::new(data.to_vec())).map_err(|e| invalid(format!("PGP iletisi okunamadı: {e}")))?;
    // GnuPG 2.4 varsayılan olarak OCB AEAD (paket 20) kullanır; bütünlük
    // korumasız eski SED paketleri (EFAIL) ise reddedilir.
    let password = Password::from(passphrase);
    let ring = TheRing {
        secret_keys: vec![&key.key],
        key_passwords: vec![&password],
        decrypt_options: DecryptionOptions::new().enable_gnupg_aead(),
        ..TheRing::default()
    };
    let (mut message, _) = message.decrypt_the_ring(ring, true).map_err(|e| invalid(format!("PGP iletisi çözülemedi: {e}")))?;
    if message.is_compressed() {
        message = message.decompress().map_err(|e| invalid(format!("PGP sıkıştırması açılamadı: {e}")))?;
    }
    let plain = Zeroizing::new(message.as_data_vec().map_err(|e| invalid(format!("PGP verisi okunamadı (bütünlük?): {e}")))?);
    let signature = if message.is_one_pass_signed() || message.is_signed() {
        let mut report = PgpSignatureReport { valid: false, signer_fingerprint: None, signer_emails: Vec::new(), created_ms: None, issuer: None };
        for candidate in verify_keys {
            let ok = message.verify(&candidate.key.primary_key).ok().or_else(|| {
                candidate.key.public_subkeys.iter().find_map(|sub| message.verify(sub).ok())
            });
            if let Some(signature) = ok {
                let (created_ms, issuer) = signature_meta(signature);
                report = PgpSignatureReport {
                    valid: true,
                    signer_fingerprint: Some(candidate.fingerprint()),
                    signer_emails: candidate.emails(),
                    created_ms,
                    issuer,
                };
                break;
            }
        }
        Some(report)
    } else {
        None
    };
    Ok(PgpDecrypted { data: plain, signature })
}
