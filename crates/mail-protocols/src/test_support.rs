//! Birim testleri için gerçek (geçici dizinde, şifreli) depo düzeneği.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, unreachable_pub)]

use rustlook_core::config::StorageConfig;
use rustlook_core::ids::AccountId;
use rustlook_core::model::{AccountKind, AuthKind, NewAccount};
use rustlook_core::ports::{BlobKey, ManualClock, MailSyncStore, StaticKeyProvider};
use std::sync::Arc;
use storage_sync::Storage;
use tempfile::TempDir;

pub const T0: i64 = 1_765_000_000_000;

pub struct Harness {
    pub _dir: TempDir,
    pub clock: Arc<ManualClock>,
    pub storage: Arc<Storage>,
    pub account: AccountId,
}

impl Harness {
    pub async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock::new(T0));
        let keys = Arc::new(StaticKeyProvider::new(BlobKey::new("t", [3; 32], [4; 32]).unwrap()));
        let (events, _) = tokio::sync::broadcast::channel(1024);
        let (storage, _) = Storage::open(StorageConfig::new(dir.path()), clock.clone(), keys, events)
            .await
            .unwrap();
        let account = AccountId::new();
        storage
            .writer()
            .upsert_account(NewAccount {
                id: account,
                kind: AccountKind::ImapSmtp,
                display_name: "Test".into(),
                email_address: "test@example.com".into(),
                auth_kind: AuthKind::Password,
                credential_ref: "test".into(),
                config: serde_json::json!({}),
            })
            .await
            .unwrap();
        Self {
            _dir: dir,
            clock,
            storage: Arc::new(storage),
            account,
        }
    }

    pub fn store(&self) -> Arc<dyn MailSyncStore> {
        self.storage.clone()
    }

    pub async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(self.storage.read().pool()).await.unwrap()
    }
}

/// Ekli, Türkçe konulu örnek ileti.
pub fn sample_message(message_id: &str, subject: &str) -> Vec<u8> {
    sample_message_with_body(message_id, subject, "Merhaba, rapor ekte.")
}

/// Gövdesi verilen örnek ileti.
pub fn sample_message_with_body(message_id: &str, subject: &str, body: &str) -> Vec<u8> {
    format!(
        "From: Ayşe <ayse@example.com>\r\nTo: Deniz <deniz@example.com>\r\nSubject: {subject}\r\n\
         Message-ID: <{message_id}>\r\nDate: Mon, 01 Dec 2025 10:00:00 +0300\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n\
         {body}\r\n--b1\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"rapor.bin\"\r\n\
         Content-Transfer-Encoding: base64\r\n\r\nAAECAwQFBgcICQ==\r\n--b1--\r\n"
    )
    .into_bytes()
}

/// Kök sertifikası verilen (veya boş) bağlantı kurucusu.
pub fn connector_with_roots(roots: Vec<rustls_pki_types::CertificateDer<'static>>) -> crate::net::Connector {
    let mut store = rustls::RootCertStore::empty();
    for cert in roots {
        store.add(cert).unwrap();
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(store)
        .with_no_client_auth();
    let mut config = crate::net::NetConfig::new(Arc::new(tls));
    config.connect_timeout = std::time::Duration::from_secs(5);
    config.io_timeout = std::time::Duration::from_secs(5);
    crate::net::Connector::new(config)
}

/// Test için kendi imzalı CA ve `localhost` sunucu sertifikası.
pub struct TestPki {
    pub ca_pem: String,
    pub server: Arc<rustls::ServerConfig>,
}

pub fn test_pki() -> TestPki {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.distinguished_name.push(rcgen::DnType::CommonName, "Rustlook test CA");
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca_params, ca_key);

    let server_key = KeyPair::generate().unwrap();
    let server_params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    let server_cert = server_params.signed_by(&server_key, &issuer).unwrap();

    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![server_cert.der().clone()],
            rustls_pki_types::PrivateKeyDer::try_from(server_key.serialize_der()).unwrap(),
        )
        .unwrap();
    TestPki {
        ca_pem: ca_cert.pem(),
        server: Arc::new(server),
    }
}
