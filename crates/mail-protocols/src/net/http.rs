//! HTTP istemcisi (OAuth2 token uç noktaları; ileride Graph/EWS). Aynı TLS
//! güven ayarlarını ve proxy'yi kullanır.

use super::connector::NetConfig;
use outlook_core::{DomainError, DomainResult};
use std::sync::Arc;

/// Kullanıcı aracısı (kimlik bilgisi veya kişisel veri içermez).
pub const USER_AGENT: &str = concat!("outlookrust/", env!("CARGO_PKG_VERSION"));

/// Ağ ayarlarından `reqwest` istemcisi kurar.
///
/// Yönlendirmeler kapalıdır: token uç noktası bir yönlendirme döndürürse
/// kimlik bilgileri başka bir ana makineye taşınmamalıdır.
///
/// # Errors
/// Proxy adresi geçersizse veya istemci kurulamazsa.
pub fn http_client(config: &NetConfig) -> DomainResult<reqwest::Client> {
    let mut tls = (*config.tls).clone();
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let mut builder = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(config.connect_timeout)
        // Toplam süre değil, okuma arası süre: büyük MIME indirmeleri kesilmez.
        .read_timeout(config.io_timeout)
        .https_only(false);
    builder = match &config.proxy {
        Some(proxy) => builder.proxy(proxy.to_reqwest()?),
        None => builder.no_proxy(),
    };
    builder
        .build()
        .map_err(|e| DomainError::Validation(format!("HTTP istemcisi kurulamadı: {e}")))
}

/// Paylaşılan istemci tutamacı.
pub type SharedHttpClient = Arc<reqwest::Client>;
