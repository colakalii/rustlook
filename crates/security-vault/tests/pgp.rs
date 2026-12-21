//! OpenPGP birlikte çalışabilirlik: GnuPG'nin ürettiği anahtar, imza ve
//! şifreli iletiler; kendi çıktılarımızın gidiş-dönüşü.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use security_vault::crypto::pgp::{self, PgpPublicKey, PgpSecretKey};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/pgp/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

#[test]
fn keys_from_gnupg() {
    let ayse = PgpPublicKey::parse_many(&fixture("ayse.pub.asc")).unwrap();
    assert_eq!(ayse.len(), 1);
    assert_eq!(ayse[0].emails(), vec!["ayse@ornek.com"]);
    assert_eq!(ayse[0].fingerprint().len(), 40);
    let secret = PgpSecretKey::parse(&fixture("ayse.sec.asc")).unwrap();
    assert_eq!(secret.fingerprint(), ayse[0].fingerprint());
    assert_eq!(secret.public_key().fingerprint(), ayse[0].fingerprint());
    assert!(PgpPublicKey::parse_many(b"cop").is_err());
}

#[test]
fn verifies_gnupg_detached_signature() {
    let entity = fixture("entity.txt");
    let keys = PgpPublicKey::parse_many(&fixture("ayse.pub.asc")).unwrap();
    let report = pgp::verify_detached(&fixture("ayse-detached.asc"), &entity, &keys).unwrap();
    assert!(report.valid, "{report:?}");
    assert_eq!(report.signer_emails, vec!["ayse@ornek.com"]);
    assert!(report.created_ms.is_some());
    let mut tampered = entity.clone();
    tampered[70] ^= 1;
    assert!(!pgp::verify_detached(&fixture("ayse-detached.asc"), &tampered, &keys).unwrap().valid);
    let unknown = pgp::verify_detached(&fixture("ayse-detached.asc"), &entity, &PgpPublicKey::parse_many(&fixture("can.pub.asc")).unwrap()).unwrap();
    assert!(!unknown.valid);
    assert!(unknown.issuer.is_some(), "bilinmeyen anahtar için yayıncı bilgisi");
}

#[test]
fn decrypts_gnupg_messages() {
    let entity = fixture("entity.txt");
    // RSA, parolasız.
    let can = PgpSecretKey::parse(&fixture("can.sec.asc")).unwrap();
    let plain = pgp::decrypt(&fixture("to-can.asc"), &can, "", &[]).unwrap();
    assert_eq!(plain.data.as_slice(), entity.as_slice());
    assert!(plain.signature.is_none());
    // Curve25519, parolalı.
    let ayse = PgpSecretKey::parse(&fixture("ayse.sec.asc")).unwrap();
    assert_eq!(pgp::decrypt(&fixture("to-ayse.asc"), &ayse, "gizli-parola", &[]).unwrap().data.as_slice(), entity.as_slice());
    assert!(pgp::decrypt(&fixture("to-ayse.asc"), &ayse, "yanlis", &[]).is_err());
    assert!(pgp::decrypt(&fixture("to-can.asc"), &ayse, "gizli-parola", &[]).is_err());
    // İmzalı + şifreli.
    let keys = PgpPublicKey::parse_many(&fixture("ayse.pub.asc")).unwrap();
    let signed = pgp::decrypt(&fixture("signed-to-can.asc"), &can, "", &keys).unwrap();
    assert_eq!(signed.data.as_slice(), entity.as_slice());
    let report = signed.signature.unwrap();
    assert!(report.valid, "{report:?}");
    assert_eq!(report.signer_emails, vec!["ayse@ornek.com"]);
}

#[test]
fn our_output_round_trips() {
    let entity = fixture("entity.txt");
    let ayse = PgpSecretKey::parse(&fixture("ayse.sec.asc")).unwrap();
    let can = PgpSecretKey::parse(&fixture("can.sec.asc")).unwrap();
    let signature = pgp::sign_detached(&ayse, "gizli-parola", &entity).unwrap();
    assert!(signature.starts_with("-----BEGIN PGP SIGNATURE-----"));
    assert!(pgp::verify_detached(signature.as_bytes(), &entity, &[ayse.public_key()]).unwrap().valid);
    assert!(pgp::sign_detached(&ayse, "yanlis", &entity).is_err());
    let rsa_sig = pgp::sign_detached(&can, "", &entity).unwrap();
    assert!(pgp::verify_detached(rsa_sig.as_bytes(), &entity, &[can.public_key()]).unwrap().valid);

    let encrypted = pgp::encrypt(&entity, &[ayse.public_key(), can.public_key()]).unwrap();
    assert!(encrypted.starts_with("-----BEGIN PGP MESSAGE-----"));
    assert_eq!(pgp::decrypt(encrypted.as_bytes(), &ayse, "gizli-parola", &[]).unwrap().data.as_slice(), entity.as_slice());
    assert_eq!(pgp::decrypt(encrypted.as_bytes(), &can, "", &[]).unwrap().data.as_slice(), entity.as_slice());
    if std::env::var_os("PGP_DUMP").is_some() {
        let dir = std::env::temp_dir();
        std::fs::write(dir.join("ours.sig.asc"), &signature).unwrap();
        std::fs::write(dir.join("ours.msg.asc"), &encrypted).unwrap();
    }
}
