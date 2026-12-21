//! CMS `EnvelopedData`: şifreleme ve çözme (RSA anahtar taşıma + AES-CBC).

use super::certs::{SmimeCertificate, invalid};
use super::oid;
use super::signed::subject_key_id;
use super::SmimeIdentity;
use aws_lc_rs::cipher::{
    AES_128, AES_192, AES_256, DecryptionContext, EncryptionContext, PaddedBlockDecryptingKey, PaddedBlockEncryptingKey,
    UnboundCipherKey,
};
use aws_lc_rs::iv::FixedLength;
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use aws_lc_rs::rsa::{
    OAEP_SHA1_MGF1SHA1, OAEP_SHA256_MGF1SHA256, OaepPrivateDecryptingKey, OaepPublicEncryptingKey, Pkcs1PrivateDecryptingKey,
    Pkcs1PublicEncryptingKey, PrivateDecryptingKey, PublicEncryptingKey,
};
use cms::cert::IssuerAndSerialNumber;
use cms::content_info::{CmsVersion, ContentInfo};
use cms::enveloped_data::{EncryptedContentInfo, EnvelopedData, KeyTransRecipientInfo, RecipientIdentifier, RecipientInfo, RecipientInfos};
use der::asn1::{Any, OctetString, SetOfVec};
use der::{Decode, Encode};
use rustlook_core::DomainResult;
use spki::AlgorithmIdentifierOwned;
use zeroize::Zeroizing;

/// RSA anahtar taşıma yöntemi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyTransport {
    /// RSAES-PKCS1-v1_5: Outlook dahil tüm istemcilerle uyumlu (varsayılan).
    #[default]
    Pkcs1v15,
    /// RSAES-OAEP (SHA-256): daha güçlü; eski istemciler açamayabilir.
    OaepSha256,
}

/// İçeriği alıcıların sertifikalarına şifreler (AES-256-CBC). Gönderilmiş
/// kopyanın okunabilmesi için çağıran kendi sertifikasını da eklemelidir.
///
/// # Errors
/// Alıcı yoksa, RSA olmayan sertifika varsa veya kodlama hatası.
pub fn encrypt(content: &[u8], recipients: &[SmimeCertificate], transport: KeyTransport) -> DomainResult<Vec<u8>> {
    if recipients.is_empty() {
        return Err(invalid("şifreleme için en az bir alıcı sertifikası gerekli".into()));
    }
    let rng = SystemRandom::new();
    let mut cek = Zeroizing::new([0_u8; 32]);
    let mut iv = [0_u8; 16];
    rng.fill(cek.as_mut()).map_err(|_| invalid("rastgele sayı üretilemedi".into()))?;
    rng.fill(&mut iv).map_err(|_| invalid("rastgele sayı üretilemedi".into()))?;
    let der_err = |e: der::Error| invalid(format!("CMS kodlama hatası: {e}"));

    let mut infos = Vec::with_capacity(recipients.len());
    for recipient in recipients {
        let spki = &recipient.cert.tbs_certificate.subject_public_key_info;
        if spki.algorithm.oid != oid::RSA_ENCRYPTION {
            return Err(invalid(format!("{}: yalnız RSA sertifikalarına şifrelenebilir", recipient.subject())));
        }
        let public = PublicEncryptingKey::from_der(&spki.to_der().map_err(der_err)?)
            .map_err(|_| invalid("alıcı anahtarı okunamadı".into()))?;
        let (enc_key, key_enc_alg) = match transport {
            KeyTransport::Pkcs1v15 => {
                let key = Pkcs1PublicEncryptingKey::new(public).map_err(|_| invalid("alıcı anahtarı uygun değil".into()))?;
                let mut out = vec![0; key.ciphertext_size()];
                let written = key.encrypt(cek.as_ref(), &mut out).map_err(|_| invalid("anahtar şifrelenemedi".into()))?.len();
                out.truncate(written);
                (out, AlgorithmIdentifierOwned { oid: oid::RSA_ENCRYPTION, parameters: Some(Any::null()) })
            }
            KeyTransport::OaepSha256 => {
                let key = OaepPublicEncryptingKey::new(public).map_err(|_| invalid("alıcı anahtarı uygun değil".into()))?;
                let mut out = vec![0; key.ciphertext_size()];
                let written =
                    key.encrypt(&OAEP_SHA256_MGF1SHA256, cek.as_ref(), &mut out, None).map_err(|_| invalid("anahtar şifrelenemedi".into()))?.len();
                out.truncate(written);
                (out, AlgorithmIdentifierOwned { oid: oid::RSAES_OAEP, parameters: Some(oaep_sha256_params()?) })
            }
        };
        infos.push(RecipientInfo::Ktri(KeyTransRecipientInfo {
            version: CmsVersion::V0,
            rid: RecipientIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
                issuer: recipient.cert.tbs_certificate.issuer.clone(),
                serial_number: recipient.cert.tbs_certificate.serial_number.clone(),
            }),
            key_enc_alg,
            enc_key: OctetString::new(enc_key).map_err(der_err)?,
        }));
    }

    let key = UnboundCipherKey::new(&AES_256, cek.as_ref()).map_err(|_| invalid("AES anahtarı kurulamadı".into()))?;
    let encryptor = PaddedBlockEncryptingKey::cbc_pkcs7(key).map_err(|_| invalid("AES-CBC kurulamadı".into()))?;
    let mut buffer = content.to_vec();
    encryptor
        .less_safe_encrypt(&mut buffer, EncryptionContext::Iv128(FixedLength::from(iv)))
        .map_err(|_| invalid("içerik şifrelenemedi".into()))?;
    let enveloped = EnvelopedData {
        version: CmsVersion::V0,
        originator_info: None,
        recip_infos: RecipientInfos(SetOfVec::try_from(infos).map_err(der_err)?),
        encrypted_content: EncryptedContentInfo {
            content_type: oid::DATA,
            content_enc_alg: AlgorithmIdentifierOwned {
                oid: oid::AES256_CBC,
                parameters: Some(Any::encode_from(&OctetString::new(iv.to_vec()).map_err(der_err)?).map_err(der_err)?),
            },
            encrypted_content: Some(OctetString::new(buffer).map_err(der_err)?),
        },
        unprotected_attrs: None,
    };
    ContentInfo { content_type: oid::ENVELOPED_DATA, content: Any::encode_from(&enveloped).map_err(der_err)? }
        .to_der()
        .map_err(der_err)
}

/// RSAES-OAEP-params: SHA-256 özet ve MGF1(SHA-256).
fn oaep_sha256_params() -> DomainResult<Any> {
    // SEQUENCE { [0] AlgId(sha256), [1] AlgId(mgf1, AlgId(sha256)) }
    const PARAMS: &[u8] = &[
        0x30, 0x2b, 0xa0, 0x0d, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0xa1, 0x1a, 0x30,
        0x18, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x08, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01,
        0x65, 0x03, 0x04, 0x02, 0x01,
    ];
    Any::from_der(PARAMS).map_err(|e| invalid(format!("OAEP parametreleri: {e}")))
}

/// OAEP parametrelerinde SHA-256 geçiyor mu (yoksa varsayılan SHA-1).
fn oaep_uses_sha256(params: Option<&Any>) -> bool {
    params.and_then(|p| p.to_der().ok()).is_some_and(|der| der.windows(9).any(|w| w == [0x06, 0x07 + 2, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04]))
}

/// `EnvelopedData`'yı kimliğin özel anahtarıyla çözer; iç MIME varlığını döndürür.
///
/// # Errors
/// İleti bu kimliğe şifrelenmemişse, algoritma desteklenmiyorsa veya veri bozuksa.
pub fn decrypt(der: &[u8], identity: &SmimeIdentity) -> DomainResult<Zeroizing<Vec<u8>>> {
    let info = ContentInfo::from_der(der).map_err(|e| invalid(format!("CMS yapısı okunamadı: {e}")))?;
    if info.content_type != oid::ENVELOPED_DATA {
        return Err(invalid("CMS içeriği EnvelopedData değil".into()));
    }
    let enveloped: EnvelopedData = info.content.decode_as().map_err(|e| invalid(format!("EnvelopedData okunamadı: {e}")))?;
    let cert = &identity.certificate;
    let own_ski = subject_key_id(cert);
    let recipient = enveloped
        .recip_infos
        .0
        .iter()
        .find_map(|ri| match ri {
            RecipientInfo::Ktri(k) => match &k.rid {
                RecipientIdentifier::IssuerAndSerialNumber(id)
                    if id.issuer == cert.cert.tbs_certificate.issuer && id.serial_number == cert.cert.tbs_certificate.serial_number =>
                {
                    Some(k)
                }
                RecipientIdentifier::SubjectKeyIdentifier(ski) if own_ski.as_ref() == Some(ski) => Some(k),
                _ => None,
            },
            _ => None,
        })
        .ok_or_else(|| invalid("ileti bu sertifikaya şifrelenmemiş".into()))?;

    let private = || PrivateDecryptingKey::from_pkcs8(identity.private_key_pkcs8()).map_err(|_| invalid("özel anahtar RSA değil".into()));
    let mut cek = Zeroizing::new(vec![0_u8; 1024]);
    let cek_len = match recipient.key_enc_alg.oid {
        oid::RSA_ENCRYPTION => {
            let key = Pkcs1PrivateDecryptingKey::new(private()?).map_err(|_| invalid("özel anahtar uygun değil".into()))?;
            key.decrypt(recipient.enc_key.as_bytes(), &mut cek).map_err(|_| invalid("oturum anahtarı çözülemedi".into()))?.len()
        }
        oid::RSAES_OAEP => {
            let key = OaepPrivateDecryptingKey::new(private()?).map_err(|_| invalid("özel anahtar uygun değil".into()))?;
            let algorithm = if oaep_uses_sha256(recipient.key_enc_alg.parameters.as_ref()) { &OAEP_SHA256_MGF1SHA256 } else { &OAEP_SHA1_MGF1SHA1 };
            key.decrypt(algorithm, recipient.enc_key.as_bytes(), &mut cek, None)
                .map_err(|_| invalid("oturum anahtarı çözülemedi".into()))?
                .len()
        }
        _ => return Err(invalid("desteklenmeyen anahtar taşıma algoritması".into())),
    };
    cek.truncate(cek_len);

    let content = &enveloped.encrypted_content;
    let algorithm = match content.content_enc_alg.oid {
        oid::AES128_CBC => &AES_128,
        oid::AES192_CBC => &AES_192,
        oid::AES256_CBC => &AES_256,
        oid::DES_EDE3_CBC => return Err(invalid("3DES ile şifrelenmiş eski ileti desteklenmiyor".into())),
        _ => return Err(invalid("desteklenmeyen içerik şifreleme algoritması".into())),
    };
    let iv: OctetString = content
        .content_enc_alg
        .parameters
        .as_ref()
        .ok_or_else(|| invalid("IV yok".into()))?
        .decode_as()
        .map_err(|e| invalid(format!("IV okunamadı: {e}")))?;
    let iv: [u8; 16] = iv.as_bytes().try_into().map_err(|_| invalid("IV uzunluğu hatalı".into()))?;
    let key = UnboundCipherKey::new(algorithm, &cek).map_err(|_| invalid("oturum anahtarı uzunluğu hatalı".into()))?;
    let decryptor = PaddedBlockDecryptingKey::cbc_pkcs7(key).map_err(|_| invalid("AES-CBC kurulamadı".into()))?;
    let mut buffer = Zeroizing::new(content.encrypted_content.as_ref().map(|c| c.as_bytes().to_vec()).unwrap_or_default());
    let plain_len = decryptor
        .decrypt(&mut buffer, DecryptionContext::Iv128(FixedLength::from(iv)))
        .map_err(|_| invalid("içerik çözülemedi (anahtar yanlış veya veri bozuk)".into()))?
        .len();
    buffer.truncate(plain_len);
    Ok(buffer)
}
