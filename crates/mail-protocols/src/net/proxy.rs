//! IMAP/SMTP gibi ham TCP protokolleri için proxy tünelleri: HTTP `CONNECT`
//! (RFC 9110 §9.3.6) ve SOCKS5 (RFC 1928, kullanıcı/parola RFC 1929).
//!
//! Hedef adı proxy'ye ad olarak iletilir (SOCKS5 `ATYP=3`): DNS çözümlemesi
//! proxy tarafında yapılır, yerel DNS sızıntısı olmaz.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rustlook_core::secret::Secret;
use rustlook_core::{DomainError, DomainResult};
use std::fmt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// En uzun HTTP proxy yanıt başlığı.
const MAX_CONNECT_RESPONSE: usize = 8 * 1024;

/// Proxy türü.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyKind {
    /// HTTP `CONNECT` tüneli.
    Http,
    /// SOCKS5.
    Socks5,
}

/// Proxy kimlik bilgisi. Parola kasadan gelir, `Debug` çıktısında görünmez.
pub struct ProxyCredentials {
    /// Kullanıcı adı.
    pub username: String,
    /// Parola.
    pub password: Secret,
}

impl Clone for ProxyCredentials {
    fn clone(&self) -> Self {
        Self {
            username: self.username.clone(),
            password: self.password.duplicate(),
        }
    }
}

impl fmt::Debug for ProxyCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyCredentials")
            .field("username", &self.username)
            .field("password", &"<gizli>")
            .finish()
    }
}

/// Proxy sunucusu.
#[derive(Debug, Clone)]
pub struct Proxy {
    /// Tür.
    pub kind: ProxyKind,
    /// Proxy ana makinesi.
    pub host: String,
    /// Proxy portu.
    pub port: u16,
    /// İsteğe bağlı kimlik bilgisi.
    pub credentials: Option<ProxyCredentials>,
}

impl Proxy {
    /// `reqwest` için proxy tanımı (HTTP istemcisi aynı proxy'yi kullanır).
    ///
    /// # Errors
    /// Adres geçersizse [`DomainError::Validation`].
    pub fn to_reqwest(&self) -> DomainResult<reqwest::Proxy> {
        // socks5h: ad çözümlemesi proxy'de.
        let scheme = match self.kind {
            ProxyKind::Http => "http",
            ProxyKind::Socks5 => "socks5h",
        };
        let url = format!("{scheme}://{}:{}", bracket_ipv6(&self.host), self.port);
        let mut proxy = reqwest::Proxy::all(url).map_err(|e| DomainError::Validation(format!("proxy adresi: {e}")))?;
        if let Some(credentials) = &self.credentials {
            let password = credentials.password.expose_text()?;
            proxy = proxy.basic_auth(&credentials.username, password);
        }
        Ok(proxy)
    }
}

fn bracket_ipv6(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

fn proxy_err(message: impl Into<String>) -> DomainError {
    DomainError::Network(format!("proxy: {}", message.into()))
}

fn io_err(context: &'static str) -> impl FnOnce(std::io::Error) -> DomainError {
    move |e| DomainError::Network(format!("proxy {context}: {e}"))
}

/// Açık proxy bağlantısı üzerinde hedefe tünel kurar.
///
/// # Errors
/// Proxy reddederse veya protokol ihlali olursa [`DomainError::Network`];
/// kimlik doğrulama reddedilirse [`DomainError::AuthRequired`].
pub async fn establish_tunnel<S>(stream: &mut S, proxy: &Proxy, host: &str, port: u16) -> DomainResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    validate_target(host)?;
    match proxy.kind {
        ProxyKind::Http => http_connect(stream, proxy.credentials.as_ref(), host, port).await,
        ProxyKind::Socks5 => socks5_connect(stream, proxy.credentials.as_ref(), host, port).await,
    }
}

fn validate_target(host: &str) -> DomainResult<()> {
    if host.is_empty() || host.len() > 255 || host.bytes().any(|b| b.is_ascii_control() || b == b' ') {
        return Err(DomainError::Validation(format!("geçersiz hedef ana makine: {host:?}")));
    }
    Ok(())
}

async fn http_connect<S>(stream: &mut S, credentials: Option<&ProxyCredentials>, host: &str, port: u16) -> DomainResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let authority = format!("{}:{port}", bracket_ipv6(host));
    let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(credentials) = credentials {
        let mut token = zeroize::Zeroizing::new(credentials.username.clone().into_bytes());
        token.push(b':');
        token.extend_from_slice(credentials.password.expose());
        request.push_str("Proxy-Authorization: Basic ");
        request.push_str(&BASE64.encode(token.as_slice()));
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    let request = zeroize::Zeroizing::new(request);
    stream.write_all(request.as_bytes()).await.map_err(io_err("CONNECT yazma"))?;
    stream.flush().await.map_err(io_err("CONNECT yazma"))?;

    // Yanıtı bayt bayt oku: başlığın ardından hedef sunucunun selamı gelebilir
    // (IMAP/SMTP önce sunucu konuşur), fazla okumak onu yutardı.
    let mut head = Vec::with_capacity(256);
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_CONNECT_RESPONSE {
            return Err(proxy_err("CONNECT yanıtı çok uzun"));
        }
        let byte = stream.read_u8().await.map_err(io_err("CONNECT yanıtı"))?;
        head.push(byte);
    }
    let status_line = head
        .split(|&b| b == b'\n')
        .next()
        .map(|line| String::from_utf8_lossy(line).trim().to_owned())
        .unwrap_or_default();
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or_default();
    let code = parts.next().and_then(|c| c.parse::<u16>().ok());
    if !version.starts_with("HTTP/1.") {
        return Err(proxy_err(format!("HTTP proxy yanıtı anlaşılamadı: {status_line:?}")));
    }
    match code {
        Some(200..=299) => Ok(()),
        Some(407) => Err(DomainError::AuthRequired("proxy kimlik doğrulaması reddedildi (407)".into())),
        _ => Err(proxy_err(format!("CONNECT reddedildi: {status_line}"))),
    }
}

const SOCKS_VERSION: u8 = 5;
const METHOD_NONE: u8 = 0x00;
const METHOD_USERPASS: u8 = 0x02;
const METHOD_REJECTED: u8 = 0xff;

fn socks_reply_text(code: u8) -> &'static str {
    match code {
        1 => "genel SOCKS sunucu hatası",
        2 => "kural setince izin verilmedi",
        3 => "ağa ulaşılamıyor",
        4 => "ana makineye ulaşılamıyor",
        5 => "bağlantı reddedildi",
        6 => "TTL doldu",
        7 => "komut desteklenmiyor",
        8 => "adres türü desteklenmiyor",
        _ => "bilinmeyen SOCKS hatası",
    }
}

async fn socks5_connect<S>(stream: &mut S, credentials: Option<&ProxyCredentials>, host: &str, port: u16) -> DomainResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let greeting: &[u8] = if credentials.is_some() {
        &[SOCKS_VERSION, 2, METHOD_NONE, METHOD_USERPASS]
    } else {
        &[SOCKS_VERSION, 1, METHOD_NONE]
    };
    stream.write_all(greeting).await.map_err(io_err("SOCKS selamı"))?;
    let mut choice = [0_u8; 2];
    stream.read_exact(&mut choice).await.map_err(io_err("SOCKS yöntem seçimi"))?;
    if choice[0] != SOCKS_VERSION {
        return Err(proxy_err("SOCKS5 olmayan yanıt"));
    }
    match (choice[1], credentials) {
        (METHOD_NONE, _) => {}
        (METHOD_USERPASS, Some(credentials)) => socks5_authenticate(stream, credentials).await?,
        (METHOD_REJECTED, _) | (METHOD_USERPASS, None) => {
            return Err(DomainError::AuthRequired("SOCKS5 proxy kabul edilebilir yöntem bulamadı".into()));
        }
        (other, _) => return Err(proxy_err(format!("SOCKS5 beklenmeyen yöntem {other:#04x}"))),
    }

    let host_len = u8::try_from(host.len()).map_err(|_| DomainError::Validation("ana makine adı çok uzun".into()))?;
    let mut request = Vec::with_capacity(7 + host.len());
    request.extend_from_slice(&[SOCKS_VERSION, 0x01, 0x00, 0x03, host_len]);
    request.extend_from_slice(host.as_bytes());
    request.extend_from_slice(&port.to_be_bytes());
    stream.write_all(&request).await.map_err(io_err("SOCKS CONNECT"))?;

    let mut reply = [0_u8; 4];
    stream.read_exact(&mut reply).await.map_err(io_err("SOCKS yanıtı"))?;
    if reply[0] != SOCKS_VERSION {
        return Err(proxy_err("SOCKS5 olmayan yanıt"));
    }
    if reply[1] != 0 {
        return Err(proxy_err(format!("SOCKS5 CONNECT reddedildi: {}", socks_reply_text(reply[1]))));
    }
    // Bağlanılan adres (kullanılmaz ama tüketilmelidir).
    let address_len = match reply[3] {
        0x01 => 4,
        0x04 => 16,
        0x03 => usize::from(stream.read_u8().await.map_err(io_err("SOCKS adres"))?),
        other => return Err(proxy_err(format!("SOCKS5 bilinmeyen adres türü {other}"))),
    };
    let mut rest = vec![0_u8; address_len + 2];
    stream.read_exact(&mut rest).await.map_err(io_err("SOCKS adres"))?;
    Ok(())
}

async fn socks5_authenticate<S>(stream: &mut S, credentials: &ProxyCredentials) -> DomainResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let user = credentials.username.as_bytes();
    let password = credentials.password.expose();
    let user_len = u8::try_from(user.len()).map_err(|_| DomainError::Validation("SOCKS kullanıcı adı çok uzun".into()))?;
    let pass_len = u8::try_from(password.len()).map_err(|_| DomainError::Validation("SOCKS parolası çok uzun".into()))?;
    let mut message = zeroize::Zeroizing::new(Vec::with_capacity(3 + user.len() + password.len()));
    message.push(0x01);
    message.push(user_len);
    message.extend_from_slice(user);
    message.push(pass_len);
    message.extend_from_slice(password);
    stream.write_all(&message).await.map_err(io_err("SOCKS kimlik doğrulama"))?;
    let mut status = [0_u8; 2];
    stream.read_exact(&mut status).await.map_err(io_err("SOCKS kimlik doğrulama"))?;
    if status[1] != 0 {
        return Err(DomainError::AuthRequired("SOCKS5 kullanıcı/parola reddedildi".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    fn proxy(kind: ProxyKind, credentials: bool) -> Proxy {
        Proxy {
            kind,
            host: "proxy.local".into(),
            port: 3128,
            credentials: credentials.then(|| ProxyCredentials {
                username: "kullanici".into(),
                password: Secret::from_text("parola"),
            }),
        }
    }

    #[tokio::test]
    async fn http_connect_with_auth_preserves_server_greeting() -> DomainResult<()> {
        let (mut client, mut server) = duplex(4096);
        let server_task = tokio::spawn(async move {
            let mut buf = vec![0_u8; 1024];
            let mut got = Vec::new();
            while !got.ends_with(b"\r\n\r\n") {
                let n = server.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                got.extend_from_slice(buf.get(..n).unwrap_or_default());
            }
            // Başlık ve hedefin selamı aynı pakette.
            let _ = server.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n* OK IMAP hazir\r\n").await;
            String::from_utf8_lossy(&got).into_owned()
        });
        establish_tunnel(&mut client, &proxy(ProxyKind::Http, true), "imap.example.com", 993).await?;
        let mut greeting = [0_u8; 17];
        client.read_exact(&mut greeting).await.map_err(io_err("test"))?;
        assert_eq!(&greeting, b"* OK IMAP hazir\r\n");
        let request = server_task.await.map_err(|e| DomainError::Network(e.to_string()))?;
        assert!(request.starts_with("CONNECT imap.example.com:993 HTTP/1.1\r\n"));
        assert!(request.contains("Proxy-Authorization: Basic a3VsbGFuaWNpOnBhcm9sYQ==\r\n"));
        Ok(())
    }

    #[tokio::test]
    async fn http_407_is_auth_required() {
        let (mut client, mut server) = duplex(4096);
        tokio::spawn(async move {
            let mut buf = [0_u8; 512];
            let _ = server.read(&mut buf).await;
            let _ = server.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n").await;
        });
        let result = establish_tunnel(&mut client, &proxy(ProxyKind::Http, false), "smtp.example.com", 587).await;
        assert!(matches!(result, Err(DomainError::AuthRequired(_))));
    }

    #[tokio::test]
    async fn socks5_with_user_password() -> DomainResult<()> {
        let (mut client, mut server) = duplex(4096);
        let server_task = tokio::spawn(async move {
            let mut greeting = [0_u8; 4];
            server.read_exact(&mut greeting).await.ok()?;
            server.write_all(&[5, METHOD_USERPASS]).await.ok()?;
            let mut header = [0_u8; 2];
            server.read_exact(&mut header).await.ok()?;
            let mut user = vec![0_u8; usize::from(header[1])];
            server.read_exact(&mut user).await.ok()?;
            let pass_len = server.read_u8().await.ok()?;
            let mut pass = vec![0_u8; usize::from(pass_len)];
            server.read_exact(&mut pass).await.ok()?;
            server.write_all(&[1, 0]).await.ok()?;
            let mut request = [0_u8; 5];
            server.read_exact(&mut request).await.ok()?;
            let mut host = vec![0_u8; usize::from(request[4]) + 2];
            server.read_exact(&mut host).await.ok()?;
            server.write_all(&[5, 0, 0, 1, 10, 0, 0, 1, 0x03, 0xe1]).await.ok()?;
            Some((greeting, user, pass, host))
        });
        establish_tunnel(&mut client, &proxy(ProxyKind::Socks5, true), "imap.example.com", 993).await?;
        let (greeting, user, pass, host) = server_task
            .await
            .map_err(|e| DomainError::Network(e.to_string()))?
            .ok_or_else(|| DomainError::Network("sahte sunucu".into()))?;
        assert_eq!(greeting, [5, 2, METHOD_NONE, METHOD_USERPASS]);
        assert_eq!(user, b"kullanici");
        assert_eq!(pass, b"parola");
        let (name, port) = host.split_at(host.len() - 2);
        assert_eq!(name, b"imap.example.com");
        assert_eq!(port, 993_u16.to_be_bytes());
        Ok(())
    }

    #[tokio::test]
    async fn socks5_refusal_is_reported() {
        let (mut client, mut server) = duplex(4096);
        tokio::spawn(async move {
            let mut greeting = [0_u8; 3];
            let _ = server.read_exact(&mut greeting).await;
            let _ = server.write_all(&[5, METHOD_NONE]).await;
            let mut request = [0_u8; 64];
            let _ = server.read(&mut request).await;
            let _ = server.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await;
        });
        let result = establish_tunnel(&mut client, &proxy(ProxyKind::Socks5, false), "imap.example.com", 993).await;
        assert!(matches!(result, Err(DomainError::Network(message)) if message.contains("bağlantı reddedildi")));
    }

    #[test]
    fn credentials_are_redacted_and_targets_validated() {
        let p = proxy(ProxyKind::Http, true);
        assert!(!format!("{p:?}").contains("parola"));
        assert!(validate_target("bad host").is_err());
        assert!(validate_target("").is_err());
        assert_eq!(bracket_ipv6("::1"), "[::1]");
        assert!(p.to_reqwest().is_ok());
    }
}
