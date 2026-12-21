//! TCP + proxy + TLS bağlantı kurucusu. IMAP ve SMTP istemcileri ağa yalnızca
//! bunun üzerinden çıkar; böylece proxy, özel kök CA ve zaman aşımları tek yerde
//! uygulanır.

use super::proxy::{Proxy, establish_tunnel};
use rustlook_core::{DomainError, DomainResult};
use rustls::client::ClientConfig;
use rustls_pki_types::ServerName;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

/// Bağlantı güvenliği.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Security {
    /// Doğrudan TLS (IMAPS 993, SMTPS 465).
    Tls,
    /// Düz bağlantı + zorunlu `STARTTLS` (IMAP 143, SMTP 587). Sunucu
    /// desteklemiyorsa bağlantı reddedilir; düz metne düşülmez.
    StartTls,
    /// Şifresiz. Yalnızca geri döngü adresindeki yerel köprüler (ör. bir
    /// şifreleme köprüsü) ve testler içindir.
    Plain,
}

/// Bağlanılacak sunucu.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Endpoint {
    /// Ana makine adı (TLS SNI ve sertifika doğrulaması için de kullanılır).
    pub host: String,
    /// Port.
    pub port: u16,
    /// Güvenlik.
    pub security: Security,
}

impl Endpoint {
    /// `Plain` yalnızca geri döngü adreslerine izinlidir.
    ///
    /// # Errors
    /// Uzak bir sunucuya şifresiz bağlantı istenirse [`DomainError::Validation`].
    pub fn validate(&self) -> DomainResult<()> {
        if self.security == Security::Plain && !is_loopback(&self.host) {
            return Err(DomainError::Validation(format!(
                "şifresiz bağlantıya yalnızca yerel adreste izin verilir: {}",
                self.host
            )));
        }
        Ok(())
    }
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Protokol istemcilerinin üzerinde çalıştığı çift yönlü akış.
pub trait MailIo: AsyncRead + AsyncWrite + Unpin + Send + fmt::Debug {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send + fmt::Debug> MailIo for T {}

/// Kutulanmış bağlantı (düz veya TLS).
pub type BoxedIo = Box<dyn MailIo>;

/// Ağ ayarları.
#[derive(Clone)]
pub struct NetConfig {
    /// TLS istemci yapılandırması ([`super::tls::client_config`]).
    pub tls: Arc<ClientConfig>,
    /// İsteğe bağlı proxy.
    pub proxy: Option<Proxy>,
    /// TCP + proxy + TLS el sıkışması için toplam süre.
    pub connect_timeout: Duration,
    /// Tek bir protokol komutunun yanıt süresi.
    pub io_timeout: Duration,
}

impl fmt::Debug for NetConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetConfig")
            .field("proxy", &self.proxy)
            .field("connect_timeout", &self.connect_timeout)
            .field("io_timeout", &self.io_timeout)
            .finish_non_exhaustive()
    }
}

impl NetConfig {
    /// Makul varsayılan süreler (bağlantı 30 sn, komut 60 sn).
    #[must_use]
    pub fn new(tls: Arc<ClientConfig>) -> Self {
        Self {
            tls,
            proxy: None,
            connect_timeout: Duration::from_secs(30),
            io_timeout: Duration::from_secs(60),
        }
    }
}

/// Bağlantı kurucu.
#[derive(Debug, Clone)]
pub struct Connector {
    config: NetConfig,
}

impl Connector {
    /// Yeni kurucu.
    #[must_use]
    pub const fn new(config: NetConfig) -> Self {
        Self { config }
    }

    /// Ayarlar.
    #[must_use]
    pub const fn config(&self) -> &NetConfig {
        &self.config
    }

    /// Ham TCP bağlantısı (gerekirse proxy tüneli üzerinden).
    ///
    /// # Errors
    /// Zaman aşımı veya bağlantı hatası [`DomainError::Network`].
    pub async fn tcp(&self, host: &str, port: u16) -> DomainResult<TcpStream> {
        let attempt = async {
            match &self.config.proxy {
                None => TcpStream::connect((host, port))
                    .await
                    .map_err(|e| DomainError::Network(format!("{host}:{port} bağlantısı: {e}"))),
                Some(proxy) => {
                    let mut stream = TcpStream::connect((proxy.host.as_str(), proxy.port))
                        .await
                        .map_err(|e| DomainError::Network(format!("proxy {}:{} bağlantısı: {e}", proxy.host, proxy.port)))?;
                    establish_tunnel(&mut stream, proxy, host, port).await?;
                    Ok(stream)
                }
            }
        };
        let stream = tokio::time::timeout(self.config.connect_timeout, attempt)
            .await
            .map_err(|_| DomainError::Network(format!("{host}:{port} bağlantısı zaman aşımına uğradı")))??;
        stream.set_nodelay(true).ok();
        Ok(stream)
    }

    /// Var olan akışı TLS ile sarar (doğrudan TLS veya `STARTTLS` sonrası).
    ///
    /// # Errors
    /// Ana makine adı geçersizse veya el sıkışma/sertifika doğrulaması başarısızsa.
    pub async fn tls<S>(&self, stream: S, host: &str) -> DomainResult<tokio_rustls::client::TlsStream<S>>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let name = ServerName::try_from(host.trim_start_matches('[').trim_end_matches(']').to_owned())
            .map_err(|e| DomainError::Validation(format!("TLS ana makine adı {host:?}: {e}")))?;
        let connector = TlsConnector::from(Arc::clone(&self.config.tls));
        tokio::time::timeout(self.config.connect_timeout, connector.connect(name, stream))
            .await
            .map_err(|_| DomainError::Network(format!("{host} TLS el sıkışması zaman aşımına uğradı")))?
            .map_err(|e| tls_err(host, &e))
    }

    /// Uç noktaya bağlanır. `StartTls` için düz akış döner; yükseltmeyi
    /// protokol istemcisi kendi komutuyla yapar ve [`Self::tls`] çağırır.
    ///
    /// # Errors
    /// [`Self::tcp`] ve [`Self::tls`] hataları; uzak sunucuya `Plain` istenirse doğrulama hatası.
    pub async fn connect(&self, endpoint: &Endpoint) -> DomainResult<BoxedIo> {
        endpoint.validate()?;
        let tcp = self.tcp(&endpoint.host, endpoint.port).await?;
        match endpoint.security {
            Security::Tls => Ok(Box::new(self.tls(tcp, &endpoint.host).await?)),
            Security::StartTls | Security::Plain => Ok(Box::new(tcp)),
        }
    }
}

fn tls_err(host: &str, error: &std::io::Error) -> DomainError {
    let text = error.to_string();
    // Sertifika hatası geçici değildir: yeniden denemek düzeltmez.
    if text.contains("certificate") || text.contains("Certificate") {
        DomainError::Crypto(format!("{host} sertifikası doğrulanamadı: {text}"))
    } else {
        DomainError::Network(format!("{host} TLS: {text}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_only_for_loopback() {
        let mut endpoint = Endpoint {
            host: "127.0.0.1".into(),
            port: 1143,
            security: Security::Plain,
        };
        assert!(endpoint.validate().is_ok());
        endpoint.host = "localhost".into();
        assert!(endpoint.validate().is_ok());
        endpoint.host = "[::1]".into();
        assert!(endpoint.validate().is_ok());
        endpoint.host = "imap.example.com".into();
        assert!(matches!(endpoint.validate(), Err(DomainError::Validation(_))));
        endpoint.security = Security::StartTls;
        assert!(endpoint.validate().is_ok());
    }
}
