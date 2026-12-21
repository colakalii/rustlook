//! S/MIME birlikte çalışabilirlik: OpenSSL'in ürettiği iletiler doğrulanır ve
//! çözülür; bizim ürettiklerimiz kendi doğrulayıcımızdan (ve elle OpenSSL'den) geçer.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use security_vault::crypto::smime::{self, KeyTransport, SmimeCertificate, SmimeIdentity, Trust};

/// 2027-01-01.
const NOW: i64 = 1_798_761_600_000;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/smime/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn cert(name: &str) -> SmimeCertificate {
    SmimeCertificate::from_pem_chain(std::str::from_utf8(&fixture(name)).unwrap()).unwrap().remove(0)
}

fn identity(name: &str) -> SmimeIdentity {
    SmimeIdentity::new(cert(&format!("{name}.pem")), vec![], fixture(&format!("{name}.pk8"))).unwrap()
}

#[test]
fn certificate_details() {
    let alice = cert("alice.pem");
    assert_eq!(alice.email_addresses(), vec!["alice@ornek.com"]);
    assert!(alice.subject().contains("Alice Yilmaz"));
    assert!(alice.is_valid_at(NOW));
    assert_eq!(smime::build_chain(&alice, &[], &[cert("ca.pem")], NOW), Trust::Trusted);
    assert!(matches!(smime::build_chain(&alice, &[], &[], NOW), Trust::Untrusted(_)));
    assert!(matches!(smime::build_chain(&alice, &[], &[cert("ca.pem")], NOW + 20 * 365 * 86_400_000), Trust::Untrusted(_)));
}

#[test]
fn verifies_openssl_signatures() {
    let entity = fixture("entity.txt");
    let anchors = [cert("ca.pem")];
    // RSA, ayrık (multipart/signed).
    let detached = smime::verify(&fixture("alice-detached.p7s"), Some(&entity), &anchors, NOW).unwrap();
    assert!(detached.all_valid(), "{detached:?}");
    assert_eq!(detached.signers[0].trust, Trust::Trusted);
    assert!(detached.signers[0].signing_time.is_some());
    assert_eq!(detached.signers[0].certificate.as_ref().unwrap().email_addresses(), vec!["alice@ornek.com"]);
    // Değiştirilmiş içerik yakalanır.
    let mut tampered = entity.clone();
    tampered[60] ^= 1;
    let bad = smime::verify(&fixture("alice-detached.p7s"), Some(&tampered), &anchors, NOW).unwrap();
    assert!(!bad.all_valid());
    assert!(bad.signers[0].error.as_deref().unwrap().contains("değiştirilmiş"));
    // ECDSA P-256, içerik yapının içinde (opaque).
    let attached = smime::verify(&fixture("bob-attached.p7m"), None, &anchors, NOW).unwrap();
    assert!(attached.all_valid(), "{attached:?}");
    assert_eq!(attached.content, entity);
}

#[test]
fn decrypts_openssl_envelopes() {
    let entity = fixture("entity.txt");
    let alice = identity("alice");
    assert_eq!(smime::decrypt(&fixture("to-alice-pkcs1.p7m"), &alice).unwrap().as_slice(), entity.as_slice());
    assert_eq!(smime::decrypt(&fixture("to-alice-oaep.p7m"), &alice).unwrap().as_slice(), entity.as_slice());
    let bob = identity("bob");
    assert!(smime::decrypt(&fixture("to-alice-pkcs1.p7m"), &bob).is_err(), "başkasına şifrelenmiş");
}

#[test]
fn our_signatures_and_envelopes_round_trip() {
    let entity = fixture("entity.txt");
    let anchors = [cert("ca.pem")];
    for name in ["alice", "bob"] {
        let id = identity(name);
        for detached in [true, false] {
            let der = smime::sign(&id, &entity, detached, NOW).unwrap();
            let verified = smime::verify(&der, detached.then_some(entity.as_slice()), &anchors, NOW).unwrap();
            assert!(verified.all_valid(), "{name} {detached}: {verified:?}");
            assert_eq!(verified.signers[0].trust, Trust::Trusted);
            assert_eq!(verified.content, entity);
        }
    }
    // Yanlış anahtar/sertifika eşleşmesi reddedilir.
    let mismatched = SmimeIdentity::new(cert("alice.pem"), vec![], fixture("bob.pk8")).unwrap();
    assert!(smime::sign(&mismatched, &entity, true, NOW).is_err());

    for transport in [KeyTransport::Pkcs1v15, KeyTransport::OaepSha256] {
        let der = smime::encrypt(&entity, &[cert("alice.pem")], transport).unwrap();
        assert_eq!(smime::decrypt(&der, &identity("alice")).unwrap().as_slice(), entity.as_slice());
    }
    assert!(smime::encrypt(&entity, &[cert("bob.pem")], KeyTransport::Pkcs1v15).is_err(), "ECDSA sertifikasına şifreleme yok");
    // Çıktıyı OpenSSL ile elle denetlemek için: SMIME_DUMP=1 cargo test
    if std::env::var_os("SMIME_DUMP").is_some() {
        let dir = std::env::temp_dir();
        std::fs::write(dir.join("ours-signed.p7s"), smime::sign(&identity("alice"), &entity, true, NOW).unwrap()).unwrap();
        std::fs::write(dir.join("ours-enc.p7m"), smime::encrypt(&entity, &[cert("alice.pem")], KeyTransport::Pkcs1v15).unwrap()).unwrap();
    }
}
