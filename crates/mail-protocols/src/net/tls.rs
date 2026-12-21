//! TLS istemci yapılandırması: işletim sistemi kök sertifikaları + kullanıcının
//! eklediği özel kök CA'lar (kurumsal ağlar, kendi imzalı Exchange).
//!
//! Kripto sağlayıcısı her zaman aws-lc-rs'dir. Sertifika doğrulamasını kapatan
//! bir seçenek bilinçli olarak yoktur.

use rustlook_core::{DomainError, DomainResult};
use rustls::RootCertStore;
use rustls::client::ClientConfig;
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;
use std::sync::Arc;

/// TLS güven ayarları.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsSettings {
    /// İşletim sisteminin kök sertifika deposu kullanılsın mı?
    pub use_native_roots: bool,
    /// PEM biçiminde ek kök CA'lar.
    pub extra_roots_pem: Vec<String>,
}

impl Default for TlsSettings {
    fn default() -> Self {
        Self {
            use_native_roots: true,
            extra_roots_pem: Vec::new(),
        }
    }
}

/// PEM metnindeki tüm sertifikaları çözer.
///
/// # Errors
/// PEM bozuksa veya hiç sertifika yoksa [`DomainError::Validation`].
pub fn parse_pem_certificates(pem: &str) -> DomainResult<Vec<CertificateDer<'static>>> {
    let certs = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| DomainError::Validation(format!("PEM sertifikası çözülemedi: {e}")))?;
    if certs.is_empty() {
        return Err(DomainError::Validation("PEM içinde sertifika yok".into()));
    }
    Ok(certs)
}

/// Kök sertifika deposunu kurar. İşletim sistemi deposunu okumak engelleyici
/// G/Ç olduğundan `spawn_blocking` içinde çalışır.
async fn root_store(settings: &TlsSettings) -> DomainResult<RootCertStore> {
    let mut roots = RootCertStore::empty();
    if settings.use_native_roots {
        let native = tokio::task::spawn_blocking(rustls_native_certs::load_native_certs)
            .await
            .map_err(|e| DomainError::TaskFailed {
                context: "kök sertifika yükleme",
                message: e.to_string(),
            })?;
        for error in &native.errors {
            tracing::warn!(%error, "işletim sistemi kök sertifikalarından biri okunamadı");
        }
        let (added, ignored) = roots.add_parsable_certificates(native.certs);
        tracing::debug!(added, ignored, "işletim sistemi kök sertifikaları");
    }
    for pem in &settings.extra_roots_pem {
        for cert in parse_pem_certificates(pem)? {
            roots
                .add(cert)
                .map_err(|e| DomainError::Validation(format!("özel kök CA eklenemedi: {e}")))?;
        }
    }
    if roots.is_empty() {
        return Err(DomainError::Validation("hiç güvenilir kök sertifika yok".into()));
    }
    Ok(roots)
}

/// aws-lc-rs sağlayıcılı, güvenli varsayılan protokollü istemci yapılandırması.
///
/// # Errors
/// Kök sertifika yoksa veya özel CA geçersizse.
pub async fn client_config(settings: &TlsSettings) -> DomainResult<Arc<ClientConfig>> {
    let roots = root_store(settings).await?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| DomainError::Crypto(format!("TLS sürümleri: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_garbage_pem() {
        assert!(parse_pem_certificates("not a certificate").is_err());
        assert!(parse_pem_certificates("-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n").is_err());
    }

    #[tokio::test]
    async fn empty_store_is_an_error() {
        let settings = TlsSettings {
            use_native_roots: false,
            extra_roots_pem: Vec::new(),
        };
        assert!(matches!(client_config(&settings).await, Err(DomainError::Validation(_))));
    }
}
