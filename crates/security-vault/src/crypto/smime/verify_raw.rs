//! Ham imza doğrulama ve imzalama (aws-lc-rs): RSA PKCS#1 v1.5, ECDSA.

use super::certs::{SmimeCertificate, invalid};
use super::oid;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{self, EcdsaKeyPair, KeyPair, RsaKeyPair, UnparsedPublicKey, VerificationAlgorithm};
use der::asn1::ObjectIdentifier;
use rustlook_core::DomainResult;

/// Özet algoritması.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Digest {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Digest {
    pub(crate) fn from_oid(oid: &ObjectIdentifier) -> Option<Self> {
        match *oid {
            oid::SHA1 => Some(Self::Sha1),
            oid::SHA256 => Some(Self::Sha256),
            oid::SHA384 => Some(Self::Sha384),
            oid::SHA512 => Some(Self::Sha512),
            _ => None,
        }
    }

    pub(crate) const fn oid(self) -> ObjectIdentifier {
        match self {
            Self::Sha1 => oid::SHA1,
            Self::Sha256 => oid::SHA256,
            Self::Sha384 => oid::SHA384,
            Self::Sha512 => oid::SHA512,
        }
    }

    pub(crate) fn digest(self, data: &[u8]) -> Vec<u8> {
        let algorithm = match self {
            Self::Sha1 => &aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY,
            Self::Sha256 => &aws_lc_rs::digest::SHA256,
            Self::Sha384 => &aws_lc_rs::digest::SHA384,
            Self::Sha512 => &aws_lc_rs::digest::SHA512,
        };
        aws_lc_rs::digest::digest(algorithm, data).as_ref().to_vec()
    }

    /// `micalg` parametresi (RFC 5751).
    pub(crate) const fn micalg(self) -> &'static str {
        match self {
            Self::Sha1 => "sha-1",
            Self::Sha256 => "sha-256",
            Self::Sha384 => "sha-384",
            Self::Sha512 => "sha-512",
        }
    }
}

/// İmza algoritması.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SignatureAlgorithm {
    Rsa(Digest),
    Ecdsa(Digest),
}

impl SignatureAlgorithm {
    /// İmza algoritması OID'inden; `rsaEncryption` gibi yalnız anahtar türü
    /// bildiren OID'lerde özet `digest`'ten alınır.
    pub(crate) fn from_oids(signature: &ObjectIdentifier, digest: Option<Digest>) -> Option<Self> {
        match *signature {
            oid::SHA1_WITH_RSA => Some(Self::Rsa(Digest::Sha1)),
            oid::SHA256_WITH_RSA => Some(Self::Rsa(Digest::Sha256)),
            oid::SHA384_WITH_RSA => Some(Self::Rsa(Digest::Sha384)),
            oid::SHA512_WITH_RSA => Some(Self::Rsa(Digest::Sha512)),
            oid::RSA_ENCRYPTION => digest.map(Self::Rsa),
            oid::ECDSA_SHA256 => Some(Self::Ecdsa(Digest::Sha256)),
            oid::ECDSA_SHA384 => Some(Self::Ecdsa(Digest::Sha384)),
            oid::ECDSA_SHA512 => Some(Self::Ecdsa(Digest::Sha512)),
            oid::EC_PUBLIC_KEY => digest.map(Self::Ecdsa),
            _ => None,
        }
    }

    pub(crate) const fn oid(self) -> ObjectIdentifier {
        match self {
            Self::Rsa(Digest::Sha1) => oid::SHA1_WITH_RSA,
            Self::Rsa(Digest::Sha256) => oid::SHA256_WITH_RSA,
            Self::Rsa(Digest::Sha384) => oid::SHA384_WITH_RSA,
            Self::Rsa(Digest::Sha512) => oid::SHA512_WITH_RSA,
            Self::Ecdsa(Digest::Sha1 | Digest::Sha256) => oid::ECDSA_SHA256,
            Self::Ecdsa(Digest::Sha384) => oid::ECDSA_SHA384,
            Self::Ecdsa(Digest::Sha512) => oid::ECDSA_SHA512,
        }
    }
}

/// `signer` sertifikasının açık anahtarıyla imzayı doğrular.
pub(crate) fn verify_signature(signer: &SmimeCertificate, algorithm: SignatureAlgorithm, data: &[u8], signature: &[u8]) -> DomainResult<()> {
    let spki = &signer.cert.tbs_certificate.subject_public_key_info;
    let key = spki.subject_public_key.as_bytes().ok_or_else(|| invalid("açık anahtar bozuk".into()))?;
    let curve = spki.algorithm.parameters.as_ref().and_then(|p| p.decode_as::<ObjectIdentifier>().ok());
    let verifier: &'static dyn VerificationAlgorithm = match (spki.algorithm.oid, algorithm, curve) {
        (oid::RSA_ENCRYPTION, SignatureAlgorithm::Rsa(Digest::Sha1), _) => &signature::RSA_PKCS1_2048_8192_SHA1_FOR_LEGACY_USE_ONLY,
        (oid::RSA_ENCRYPTION, SignatureAlgorithm::Rsa(Digest::Sha256), _) => &signature::RSA_PKCS1_2048_8192_SHA256,
        (oid::RSA_ENCRYPTION, SignatureAlgorithm::Rsa(Digest::Sha384), _) => &signature::RSA_PKCS1_2048_8192_SHA384,
        (oid::RSA_ENCRYPTION, SignatureAlgorithm::Rsa(Digest::Sha512), _) => &signature::RSA_PKCS1_2048_8192_SHA512,
        (oid::EC_PUBLIC_KEY, SignatureAlgorithm::Ecdsa(Digest::Sha256), Some(oid::P256)) => &signature::ECDSA_P256_SHA256_ASN1,
        (oid::EC_PUBLIC_KEY, SignatureAlgorithm::Ecdsa(Digest::Sha384), Some(oid::P256)) => &signature::ECDSA_P256_SHA384_ASN1,
        (oid::EC_PUBLIC_KEY, SignatureAlgorithm::Ecdsa(Digest::Sha256), Some(oid::P384)) => &signature::ECDSA_P384_SHA256_ASN1,
        (oid::EC_PUBLIC_KEY, SignatureAlgorithm::Ecdsa(Digest::Sha384), Some(oid::P384)) => &signature::ECDSA_P384_SHA384_ASN1,
        _ => return Err(invalid("desteklenmeyen imza algoritması".into())),
    };
    UnparsedPublicKey::new(verifier, key)
        .verify(data, signature)
        .map_err(|_| invalid("imza doğrulanamadı".into()))
}

/// PKCS#8 özel anahtar (RSA veya ECDSA P-256/P-384).
pub(crate) enum SigningKey {
    Rsa(RsaKeyPair),
    Ecdsa(EcdsaKeyPair, Digest),
}

impl std::fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Rsa(_) => "SigningKey::Rsa",
            Self::Ecdsa(..) => "SigningKey::Ecdsa",
        })
    }
}

impl SigningKey {
    pub(crate) fn from_pkcs8(der: &[u8]) -> DomainResult<Self> {
        if let Ok(rsa) = RsaKeyPair::from_pkcs8(der) {
            return Ok(Self::Rsa(rsa));
        }
        if let Ok(ec) = EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_ASN1_SIGNING, der) {
            return Ok(Self::Ecdsa(ec, Digest::Sha256));
        }
        if let Ok(ec) = EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P384_SHA384_ASN1_SIGNING, der) {
            return Ok(Self::Ecdsa(ec, Digest::Sha384));
        }
        Err(invalid("özel anahtar PKCS#8 RSA veya ECDSA değil".into()))
    }

    pub(crate) const fn algorithm(&self) -> SignatureAlgorithm {
        match self {
            Self::Rsa(_) => SignatureAlgorithm::Rsa(Digest::Sha256),
            Self::Ecdsa(_, digest) => SignatureAlgorithm::Ecdsa(*digest),
        }
    }

    pub(crate) fn public_key(&self) -> &[u8] {
        match self {
            Self::Rsa(k) => k.public_key().as_ref(),
            Self::Ecdsa(k, _) => k.public_key().as_ref(),
        }
    }

    pub(crate) fn sign(&self, data: &[u8]) -> DomainResult<Vec<u8>> {
        let rng = SystemRandom::new();
        match self {
            Self::Rsa(key) => {
                let mut signature = vec![0; key.public_modulus_len()];
                key.sign(&signature::RSA_PKCS1_SHA256, &rng, data, &mut signature)
                    .map_err(|_| invalid("RSA imzalama başarısız".into()))?;
                Ok(signature)
            }
            Self::Ecdsa(key, _) => {
                Ok(key.sign(&rng, data).map_err(|_| invalid("ECDSA imzalama başarısız".into()))?.as_ref().to_vec())
            }
        }
    }
}
