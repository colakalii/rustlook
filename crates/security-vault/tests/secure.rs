//! Üst düzey açma/koruma: S/MIME ve PGP/MIME, iç içe katmanlar, OpenSSL iletileri.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use security_vault::crypto::mime::{self, SecureKind};
use security_vault::crypto::pgp::{PgpPublicKey, PgpSecretKey};
use security_vault::crypto::secure::{self, OpenKeys, Protection};
use security_vault::crypto::smime::{KeyTransport, SmimeCertificate, SmimeIdentity, Trust};
use zeroize::Zeroizing;

const NOW: i64 = 1_798_761_600_000;

fn fixture(path: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/{path}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn cert(name: &str) -> SmimeCertificate {
    SmimeCertificate::from_pem_chain(std::str::from_utf8(&fixture(&format!("smime/{name}"))).unwrap()).unwrap().remove(0)
}

fn identity(name: &str) -> SmimeIdentity {
    SmimeIdentity::new(cert(&format!("{name}.pem")), vec![], fixture(&format!("smime/{name}.pk8"))).unwrap()
}

const ENTITY: &[u8] = b"Content-Type: text/plain; charset=utf-8\n\nGizli teklif: 1.250.000 TL\n";

#[test]
fn smime_sign_and_encrypt_round_trip() {
    let alice = identity("alice");
    let protected = secure::protect(
        ENTITY,
        &Protection::Smime { sign: Some(&alice), encrypt_to: &[cert("alice.pem")], transport: KeyTransport::Pkcs1v15 },
        NOW,
    )
    .unwrap();
    assert_eq!(mime::classify(&protected), SecureKind::SmimeEnveloped);
    assert!(!protected.windows(12).any(|w| w == b"Gizli teklif"), "düz metin sızmamalı");
    let identities = [alice];
    let anchors = [cert("ca.pem")];
    let opened = secure::open(&protected, &OpenKeys { smime_identities: &identities, smime_anchors: &anchors, now_ms: NOW, ..OpenKeys::default() }).unwrap();
    assert!(opened.encrypted);
    assert_eq!(opened.entity.as_slice(), mime::canonicalize(ENTITY).as_slice());
    assert_eq!(opened.signatures.len(), 1);
    assert!(opened.signatures[0].is_valid());
    assert!(opened.signatures[0].signer_matches("Alice@Ornek.com"));
    assert!(!opened.signatures[0].signer_matches("mallory@kotu.com"));
    // Anahtarsız açma denemesi anlamlı hata verir.
    assert!(secure::open(&protected, &OpenKeys::default()).is_err());
}

#[test]
fn opens_openssl_messages() {
    let identities = [identity("alice")];
    let anchors = [cert("ca.pem")];
    let keys = OpenKeys { smime_identities: &identities, smime_anchors: &anchors, now_ms: NOW, ..OpenKeys::default() };
    // LF satır sonlu dosya (taşımada CRLF kaybolmuş gibi).
    let signed = secure::open(&fixture("smime/openssl-multipart-signed.eml"), &keys).unwrap();
    assert!(!signed.encrypted);
    match &signed.signatures[0] {
        secure::SignatureInfo::Smime(report) => {
            assert!(report.signature_valid, "{report:?}");
            assert_eq!(report.trust, Trust::Trusted);
        }
        other => panic!("{other:?}"),
    }
    assert!(String::from_utf8_lossy(&signed.entity).contains("Merhaba Bob"));
    let both = secure::open(&fixture("smime/openssl-signed-then-encrypted.eml"), &keys).unwrap();
    assert!(both.encrypted);
    assert!(both.signatures[0].is_valid(), "{:?}", both.signatures);
    assert!(String::from_utf8_lossy(&both.entity).contains("Merhaba Bob"));
}

#[test]
fn pgp_mime_round_trip() {
    let ayse = PgpSecretKey::parse(&fixture("pgp/ayse.sec.asc")).unwrap();
    let can = PgpSecretKey::parse(&fixture("pgp/can.sec.asc")).unwrap();
    let recipients = [can.public_key(), ayse.public_key()];
    let protected = secure::protect(ENTITY, &Protection::Pgp { sign: Some((&ayse, "gizli-parola")), encrypt_to: &recipients }, NOW).unwrap();
    assert_eq!(mime::classify(&protected), SecureKind::PgpEncrypted);
    let secrets = [(can, Zeroizing::new(String::new()))];
    let publics: Vec<PgpPublicKey> = vec![ayse.public_key()];
    let opened = secure::open(&protected, &OpenKeys { pgp_secret: &secrets, pgp_public: &publics, now_ms: NOW, ..OpenKeys::default() }).unwrap();
    assert!(opened.encrypted);
    assert_eq!(opened.entity.as_slice(), mime::canonicalize(ENTITY).as_slice());
    assert_eq!(opened.signatures.len(), 1);
    assert!(opened.signatures[0].signer_matches("ayse@ornek.com"));

    // Yalnız imza: değiştirilirse geçersiz.
    let signed = secure::protect(ENTITY, &Protection::Pgp { sign: Some((&ayse, "gizli-parola")), encrypt_to: &[] }, NOW).unwrap();
    assert_eq!(mime::classify(&signed), SecureKind::PgpSigned);
    let keys = OpenKeys { pgp_public: &publics, now_ms: NOW, ..OpenKeys::default() };
    assert!(secure::open(&signed, &keys).unwrap().signatures[0].is_valid());
    let tampered = String::from_utf8(signed).unwrap().replace("1.250.000", "9.250.000");
    assert!(!secure::open(tampered.as_bytes(), &keys).unwrap().signatures[0].is_valid());
}
