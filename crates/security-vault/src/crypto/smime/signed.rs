//! CMS `SignedData`: imza doğrulama ve imzalama (RFC 5652, RFC 8551).

use super::certs::{SmimeCertificate, Trust, build_chain, invalid};
use super::oid;
use super::verify_raw::{Digest, SignatureAlgorithm, SigningKey, verify_signature};
use super::SmimeIdentity;
use cms::cert::{CertificateChoices, IssuerAndSerialNumber};
use cms::content_info::{CmsVersion, ContentInfo};
use cms::signed_data::{CertificateSet, EncapsulatedContentInfo, SignedData, SignerIdentifier, SignerInfo, SignerInfos};
use der::asn1::{Any, OctetString, SetOfVec, UtcTime};
use der::{Decode, Encode};
use rustlook_core::DomainResult;
use spki::AlgorithmIdentifierOwned;
use x509_cert::attr::Attribute;
use x509_cert::ext::pkix::SubjectKeyIdentifier;

/// Tek bir imzacının doğrulama sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignerReport {
    /// İmzacı sertifikası (iletide bulunduysa).
    pub certificate: Option<SmimeCertificate>,
    /// Kriptografik imza geçerli mi.
    pub signature_valid: bool,
    /// Güven zinciri.
    pub trust: Trust,
    /// İmza zamanı (`signingTime`, Unix ms).
    pub signing_time: Option<i64>,
    /// Geçersizse nedeni.
    pub error: Option<String>,
}

/// `SignedData` doğrulama sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSignedData {
    /// İmzalı içerik (ayrık imzada çağıranın verdiği içerik).
    pub content: Vec<u8>,
    /// İmzacılar.
    pub signers: Vec<SignerReport>,
    /// İletideki tüm sertifikalar (alıcı sertifikalarını öğrenmek için).
    pub certificates: Vec<SmimeCertificate>,
}

impl VerifiedSignedData {
    /// En az bir imzacı var ve hepsinin imzası geçerli mi.
    #[must_use]
    pub fn all_valid(&self) -> bool {
        !self.signers.is_empty() && self.signers.iter().all(|s| s.signature_valid)
    }
}

/// DER kodlu `ContentInfo(SignedData)` doğrular. `detached` verilirse ayrık
/// imzadır (multipart/signed); verilmezse içerik `SignedData` içindedir.
///
/// # Errors
/// Yapı bozuksa veya içerik yoksa. Tek bir imzacının geçersizliği hata değil,
/// raporda belirtilir.
pub fn verify(der: &[u8], detached: Option<&[u8]>, anchors: &[SmimeCertificate], now_ms: i64) -> DomainResult<VerifiedSignedData> {
    let info = ContentInfo::from_der(der).map_err(|e| invalid(format!("CMS yapısı okunamadı: {e}")))?;
    if info.content_type != oid::SIGNED_DATA {
        return Err(invalid("CMS içeriği SignedData değil".into()));
    }
    let signed: SignedData = info.content.decode_as().map_err(|e| invalid(format!("SignedData okunamadı: {e}")))?;
    let content = match (detached, signed.encap_content_info.econtent.as_ref()) {
        (Some(content), _) => content.to_vec(),
        (None, Some(econtent)) => {
            let octets: OctetString = econtent.decode_as().map_err(|e| invalid(format!("içerik okunamadı: {e}")))?;
            octets.into_bytes()
        }
        (None, None) => return Err(invalid("ayrık imza için içerik verilmedi".into())),
    };
    let certificates: Vec<SmimeCertificate> = signed
        .certificates
        .iter()
        .flat_map(|set| set.0.iter())
        .filter_map(|choice| match choice {
            CertificateChoices::Certificate(cert) => SmimeCertificate::from_cert(cert.clone()).ok(),
            CertificateChoices::Other(_) => None,
        })
        .collect();
    let signers = signed
        .signer_infos
        .0
        .iter()
        .map(|info| verify_signer(info, &signed.encap_content_info, &content, &certificates, anchors, now_ms))
        .collect();
    Ok(VerifiedSignedData { content, signers, certificates })
}

fn find_signer<'a>(sid: &SignerIdentifier, certificates: &'a [SmimeCertificate]) -> Option<&'a SmimeCertificate> {
    certificates.iter().find(|c| match sid {
        SignerIdentifier::IssuerAndSerialNumber(id) => {
            c.cert.tbs_certificate.issuer == id.issuer && c.cert.tbs_certificate.serial_number == id.serial_number
        }
        SignerIdentifier::SubjectKeyIdentifier(ski) => subject_key_id(c).is_some_and(|own| own == *ski),
    })
}

pub(crate) fn subject_key_id(cert: &SmimeCertificate) -> Option<SubjectKeyIdentifier> {
    const SKI: der::asn1::ObjectIdentifier = der::asn1::ObjectIdentifier::new_unwrap("2.5.29.14");
    cert.cert
        .tbs_certificate
        .extensions
        .iter()
        .flatten()
        .find(|e| e.extn_id == SKI)
        .and_then(|e| SubjectKeyIdentifier::from_der(e.extn_value.as_bytes()).ok())
}

fn attr(attrs: &SetOfVec<Attribute>, id: der::asn1::ObjectIdentifier) -> Option<&Any> {
    attrs.iter().find(|a| a.oid == id).and_then(|a| a.values.iter().next())
}

fn verify_signer(
    info: &SignerInfo,
    encap: &EncapsulatedContentInfo,
    content: &[u8],
    certificates: &[SmimeCertificate],
    anchors: &[SmimeCertificate],
    now_ms: i64,
) -> SignerReport {
    let certificate = find_signer(&info.sid, certificates).cloned();
    let mut report = SignerReport {
        certificate: certificate.clone(),
        signature_valid: false,
        trust: Trust::Untrusted("imzacı sertifikası iletide yok".into()),
        signing_time: None,
        error: None,
    };
    let result = (|| -> DomainResult<()> {
        let cert = certificate.as_ref().ok_or_else(|| invalid("imzacı sertifikası iletide yok".into()))?;
        let digest = Digest::from_oid(&info.digest_alg.oid).ok_or_else(|| invalid("desteklenmeyen özet algoritması".into()))?;
        let algorithm = SignatureAlgorithm::from_oids(&info.signature_algorithm.oid, Some(digest))
            .ok_or_else(|| invalid("desteklenmeyen imza algoritması".into()))?;
        let content_digest = digest.digest(content);
        let signed_bytes = match info.signed_attrs.as_ref() {
            Some(attrs) => {
                let message_digest: OctetString = attr(attrs, oid::ATTR_MESSAGE_DIGEST)
                    .ok_or_else(|| invalid("messageDigest özniteliği yok".into()))?
                    .decode_as()
                    .map_err(|e| invalid(format!("messageDigest okunamadı: {e}")))?;
                if message_digest.as_bytes() != content_digest.as_slice() {
                    return Err(invalid("içerik imzadan sonra değiştirilmiş".into()));
                }
                if let Some(content_type) = attr(attrs, oid::ATTR_CONTENT_TYPE)
                    && content_type.decode_as::<der::asn1::ObjectIdentifier>().ok() != Some(encap.econtent_type)
                {
                    return Err(invalid("contentType özniteliği uyuşmuyor".into()));
                }
                if let Some(time) = attr(attrs, oid::ATTR_SIGNING_TIME) {
                    report.signing_time = time
                        .to_der()
                        .ok()
                        .and_then(|der| x509_cert::time::Time::from_der(&der).ok())
                        .and_then(|t| i64::try_from(t.to_unix_duration().as_millis()).ok());
                }
                attrs.to_der().map_err(|e| invalid(format!("öznitelikler kodlanamadı: {e}")))?
            }
            None => content.to_vec(),
        };
        verify_signature(cert, algorithm, &signed_bytes, info.signature.as_bytes())
    })();
    match result {
        Ok(()) => {
            report.signature_valid = true;
            if let Some(cert) = certificate.as_ref() {
                // Sertifika imza anında geçerliyse zaman damgasıyla değerlendir.
                let at = report.signing_time.filter(|t| cert.is_valid_at(*t)).unwrap_or(now_ms);
                report.trust = build_chain(cert, certificates, anchors, at);
            }
        }
        Err(e) => report.error = Some(e.to_string()),
    }
    report
}

/// İçeriği imzalar; `detached` ise içerik yapıya konmaz (multipart/signed).
/// Öznitelikler: `contentType`, `signingTime`, `messageDigest`. İmzacı ve
/// zincir sertifikaları eklenir.
///
/// # Errors
/// Anahtar sertifikayla eşleşmiyorsa veya kodlama hatası.
pub fn sign(identity: &SmimeIdentity, content: &[u8], detached: bool, now_ms: i64) -> DomainResult<Vec<u8>> {
    let key = SigningKey::from_pkcs8(identity.private_key_pkcs8())?;
    let cert = &identity.certificate;
    let spki_key = cert.cert.tbs_certificate.subject_public_key_info.subject_public_key.as_bytes().unwrap_or_default();
    if spki_key != key.public_key() {
        return Err(invalid("özel anahtar sertifikayla eşleşmiyor".into()));
    }
    let algorithm = key.algorithm();
    let digest = match algorithm {
        SignatureAlgorithm::Rsa(d) | SignatureAlgorithm::Ecdsa(d) => d,
    };
    let der_err = |e: der::Error| invalid(format!("CMS kodlama hatası: {e}"));
    fn any<T: Encode>(value: &T) -> DomainResult<Any> {
        let der = value.to_der().map_err(|e| invalid(format!("CMS kodlama hatası: {e}")))?;
        Any::from_der(&der).map_err(|e| invalid(format!("CMS kodlama hatası: {e}")))
    }
    let seconds = u64::try_from(now_ms / 1000).unwrap_or(0);
    let signing_time = UtcTime::from_unix_duration(std::time::Duration::from_secs(seconds)).map_err(der_err)?;
    let attrs: Vec<Attribute> = vec![
        Attribute { oid: oid::ATTR_CONTENT_TYPE, values: SetOfVec::try_from(vec![any(&oid::DATA)?]).map_err(der_err)? },
        Attribute {
            oid: oid::ATTR_SIGNING_TIME,
            values: SetOfVec::try_from(vec![any(&x509_cert::time::Time::UtcTime(signing_time))?]).map_err(der_err)?,
        },
        Attribute {
            oid: oid::ATTR_MESSAGE_DIGEST,
            values: SetOfVec::try_from(vec![any(&OctetString::new(digest.digest(content)).map_err(der_err)?)?]).map_err(der_err)?,
        },
    ];
    let signed_attrs = SetOfVec::try_from(attrs).map_err(der_err)?;
    let signature = key.sign(&signed_attrs.to_der().map_err(der_err)?)?;
    let digest_alg = AlgorithmIdentifierOwned { oid: digest.oid(), parameters: None };
    let signature_algorithm = AlgorithmIdentifierOwned {
        oid: algorithm.oid(),
        parameters: matches!(algorithm, SignatureAlgorithm::Rsa(_)).then(Any::null),
    };
    let signer = SignerInfo {
        version: CmsVersion::V1,
        sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
            issuer: cert.cert.tbs_certificate.issuer.clone(),
            serial_number: cert.cert.tbs_certificate.serial_number.clone(),
        }),
        digest_alg: digest_alg.clone(),
        signed_attrs: Some(signed_attrs),
        signature_algorithm,
        signature: OctetString::new(signature).map_err(der_err)?,
        unsigned_attrs: None,
    };
    let mut certs = vec![CertificateChoices::Certificate(cert.cert.clone())];
    certs.extend(identity.chain.iter().map(|c| CertificateChoices::Certificate(c.cert.clone())));
    let econtent = if detached { None } else { Some(any(&OctetString::new(content.to_vec()).map_err(der_err)?)?) };
    let signed = SignedData {
        version: CmsVersion::V1,
        digest_algorithms: SetOfVec::try_from(vec![digest_alg]).map_err(der_err)?,
        encap_content_info: EncapsulatedContentInfo { econtent_type: oid::DATA, econtent },
        certificates: Some(CertificateSet(SetOfVec::try_from(certs).map_err(der_err)?)),
        crls: None,
        signer_infos: SignerInfos(SetOfVec::try_from(vec![signer]).map_err(der_err)?),
    };
    ContentInfo { content_type: oid::SIGNED_DATA, content: any(&signed)? }.to_der().map_err(der_err)
}
