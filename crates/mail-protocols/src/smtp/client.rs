//! SMTP istemcisi (RFC 5321) ve uzantıları: `STARTTLS` (RFC 3207), `AUTH`
//! `PLAIN`/`LOGIN`/`XOAUTH2` (RFC 4954), `SIZE` (RFC 1870), `8BITMIME`,
//! `SMTPUTF8` (RFC 6531) ve DSN (RFC 3461).
//!
//! `DATA` gövdesi akış olarak gönderilir; ileti boyutundan bağımsız olarak
//! bellekte en fazla bir okuma parçası bulunur.

use super::dot::write_data;
use super::reply::{Reply, read_reply};
use crate::auth::{Credentials, sasl};
use crate::net::{BoxedIo, Connector, Endpoint, Security};
use rustlook_core::model::DsnRequest;
use rustlook_core::ports::BoxedAsyncRead;
use rustlook_core::{DomainError, DomainResult};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};

/// İstemcinin `EHLO` adı. Gerçek ana makine adı (kişisel bilgi olabilir)
/// sızdırılmaz; adres değişmezi kullanılır (RFC 5321 §4.1.3).
const EHLO_NAME: &str = "[127.0.0.1]";

/// Sunucunun `EHLO` ile bildirdiği uzantılar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Extensions {
    /// `SIZE` sınırı (0 = sınırsız/bildirilmedi).
    pub size: Option<u64>,
    /// `STARTTLS`.
    pub starttls: bool,
    /// `8BITMIME`.
    pub eight_bit: bool,
    /// `SMTPUTF8`.
    pub smtputf8: bool,
    /// `DSN`.
    pub dsn: bool,
    /// `AUTH` mekanizmaları (büyük harf).
    pub auth: Vec<String>,
}

impl Extensions {
    fn parse(reply: &Reply) -> Self {
        let mut ext = Self::default();
        for line in reply.lines.iter().skip(1) {
            let mut words = line.split_whitespace();
            let keyword = words.next().unwrap_or_default().to_ascii_uppercase();
            match keyword.as_str() {
                "SIZE" => ext.size = Some(words.next().and_then(|n| n.parse().ok()).unwrap_or(0)),
                "STARTTLS" => ext.starttls = true,
                "8BITMIME" => ext.eight_bit = true,
                "SMTPUTF8" => ext.smtputf8 = true,
                "DSN" => ext.dsn = true,
                "AUTH" => ext.auth.extend(words.map(str::to_ascii_uppercase)),
                _ => {}
            }
        }
        ext
    }
}

/// Zarf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    /// `MAIL FROM`.
    pub from: String,
    /// `RCPT TO` listesi.
    pub recipients: Vec<String>,
    /// DSN isteği.
    pub dsn: Option<DsnRequest>,
    /// DSN `ENVID` (ileti kimliği; xtext ile kodlanır).
    pub envelope_id: Option<String>,
}

/// Gönderim sonucu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SendReport {
    /// Kabul edilen alıcılar.
    pub accepted: Vec<String>,
    /// Reddedilen alıcılar ve nedenleri (kısmi başarı).
    pub rejected: Vec<(String, String)>,
    /// Gönderilen ileti baytları.
    pub bytes: u64,
    /// Sunucunun son yanıtı (kuyruk kimliği içerir).
    pub server_reply: String,
}

/// Adresi doğrular; ASCII dışı karakter varsa `SMTPUTF8` gerekir.
fn validate_address(address: &str) -> DomainResult<bool> {
    if address.len() > 320
        || address.bytes().any(|b| b.is_ascii_control() || b == b' ' || b == b'<' || b == b'>')
        || (!address.is_empty() && !address.contains('@'))
    {
        return Err(DomainError::Validation(format!("geçersiz e-posta adresi: {address:?}")));
    }
    Ok(!address.is_ascii())
}

/// RFC 3461 xtext.
fn xtext(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if (b'!'..=b'~').contains(&byte) && byte != b'+' && byte != b'=' {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("+{byte:02X}"));
        }
    }
    out
}

/// Açık, kimliği doğrulanmış SMTP bağlantısı.
pub struct SmtpConnection {
    stream: BufReader<BoxedIo>,
    extensions: Extensions,
    io_timeout: Duration,
}

impl std::fmt::Debug for SmtpConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpConnection").field("extensions", &self.extensions).finish_non_exhaustive()
    }
}

impl SmtpConnection {
    /// Bağlanır, gerekirse `STARTTLS` yapar ve oturum açar.
    ///
    /// # Errors
    /// Ağ hatası, TLS hatası, `STARTTLS` desteklenmiyorsa [`DomainError::Crypto`],
    /// kimlik reddedilirse [`DomainError::AuthRequired`].
    pub async fn open(connector: &Connector, endpoint: &Endpoint, credentials: &Credentials) -> DomainResult<Self> {
        let io_timeout = connector.config().io_timeout;
        let io = connector.connect(endpoint).await?;
        let mut conn = Self {
            stream: BufReader::new(io),
            extensions: Extensions::default(),
            io_timeout,
        };
        let greeting = conn.read().await?;
        if greeting.code != 220 {
            return Err(greeting.into_error("selam"));
        }
        conn.ehlo().await?;
        if endpoint.security == Security::StartTls {
            if !conn.extensions.starttls {
                return Err(DomainError::Crypto("SMTP sunucusu STARTTLS sunmuyor; şifresiz gönderilmez".into()));
            }
            conn.require("STARTTLS", "STARTTLS", |r| r.code == 220).await?;
            // STARTTLS'ten sonra tamponda veri kalmışsa bu bir enjeksiyon girişimidir (CVE-2011-0411 sınıfı).
            if !conn.stream.buffer().is_empty() {
                return Err(DomainError::Crypto("STARTTLS sonrasında beklenmeyen düz metin veri".into()));
            }
            let plain = conn.stream.into_inner();
            let tls: BoxedIo = Box::new(connector.tls(plain, &endpoint.host).await?);
            conn.stream = BufReader::new(tls);
            conn.ehlo().await?;
        }
        conn.authenticate(credentials).await?;
        Ok(conn)
    }

    /// Sunucu uzantıları.
    #[must_use]
    pub const fn extensions(&self) -> &Extensions {
        &self.extensions
    }

    async fn read(&mut self) -> DomainResult<Reply> {
        tokio::time::timeout(self.io_timeout, read_reply(&mut self.stream))
            .await
            .map_err(|_| DomainError::Network("SMTP yanıtı zaman aşımı".into()))?
    }

    async fn write_line(&mut self, line: &str) -> DomainResult<()> {
        let io = async {
            let stream = self.stream.get_mut();
            stream.write_all(line.as_bytes()).await?;
            stream.write_all(b"\r\n").await?;
            stream.flush().await
        };
        tokio::time::timeout(self.io_timeout, io)
            .await
            .map_err(|_| DomainError::Network("SMTP yazma zaman aşımı".into()))?
            .map_err(|e| DomainError::Network(format!("SMTP yazma: {e}")))
    }

    async fn command(&mut self, line: &str) -> DomainResult<Reply> {
        self.write_line(line).await?;
        self.read().await
    }

    async fn require(&mut self, context: &str, line: &str, ok: impl Fn(&Reply) -> bool) -> DomainResult<Reply> {
        let reply = self.command(line).await?;
        if ok(&reply) { Ok(reply) } else { Err(reply.into_error(context)) }
    }

    async fn ehlo(&mut self) -> DomainResult<()> {
        let reply = self.require("EHLO", &format!("EHLO {EHLO_NAME}"), Reply::is_success).await?;
        self.extensions = Extensions::parse(&reply);
        Ok(())
    }

    async fn authenticate(&mut self, credentials: &Credentials) -> DomainResult<()> {
        let supports = |m: &str| self.extensions.auth.iter().any(|a| a == m);
        let (plain, login, xoauth2) = (supports("PLAIN"), supports("LOGIN"), supports("XOAUTH2"));
        let result = match credentials {
            Credentials::Password { username, password } if plain => {
                let message = sasl::plain_message(username, password)?;
                let line = zeroize::Zeroizing::new(format!("AUTH PLAIN {}", sasl::encode(&message).as_str()));
                self.command(&line).await?
            }
            Credentials::Password { username, password } if login => {
                self.require("AUTH LOGIN", "AUTH LOGIN", |r| r.code == 334).await?;
                self.require("AUTH LOGIN", &sasl::encode(username.as_bytes()), |r| r.code == 334)
                    .await?;
                self.command(&sasl::encode(password.expose())).await?
            }
            Credentials::Password { .. } => {
                return Err(DomainError::Validation("SMTP sunucusu PLAIN/LOGIN sunmuyor".into()));
            }
            Credentials::OAuth2 { username, tokens } => {
                if !xoauth2 {
                    return Err(DomainError::Validation("SMTP sunucusu XOAUTH2 sunmuyor".into()));
                }
                let token = tokens.access_token().await?;
                let message = sasl::xoauth2_message(username, &token)?;
                let line = zeroize::Zeroizing::new(format!("AUTH XOAUTH2 {}", sasl::encode(&message).as_str()));
                let mut reply = self.command(&line).await?;
                if reply.code == 334 {
                    // Hata ayrıntısı (base64 JSON); boş yanıtla sonlandır.
                    reply = self.command("").await?;
                }
                if !reply.is_success() {
                    tokens.invalidate().await;
                }
                reply
            }
        };
        match result.code {
            235 => Ok(()),
            454 | 421 => Err(result.into_error("AUTH")),
            _ => Err(DomainError::AuthRequired(format!("SMTP oturum açma reddedildi: {}", result.text()))),
        }
    }

    /// Bağlantı hâlâ kullanılabilir mi (havuzdan alırken)?
    ///
    /// # Errors
    /// Ağ hatası veya olumsuz yanıt.
    pub async fn reset(&mut self) -> DomainResult<()> {
        self.require("RSET", "RSET", Reply::is_success).await.map(|_| ())
    }

    /// İletiyi gönderir.
    ///
    /// # Errors
    /// Tüm alıcılar reddedilirse veya sunucu iletiyi reddederse; 4xx [`DomainError::Network`]
    /// (yeniden denenir), 5xx [`DomainError::Validation`] (kalıcı).
    pub async fn send(&mut self, envelope: &Envelope, size: u64, mut message: BoxedAsyncRead) -> DomainResult<SendReport> {
        if envelope.recipients.is_empty() {
            return Err(DomainError::Validation("alıcı yok".into()));
        }
        let mut needs_utf8 = validate_address(&envelope.from)?;
        for rcpt in &envelope.recipients {
            needs_utf8 |= validate_address(rcpt)?;
        }
        if needs_utf8 && !self.extensions.smtputf8 {
            return Err(DomainError::Validation("ASCII dışı adres için sunucu SMTPUTF8 desteklemiyor".into()));
        }
        if let Some(limit) = self.extensions.size.filter(|l| *l > 0)
            && size > limit
        {
            return Err(DomainError::Validation(format!("ileti boyutu ({size}) sunucu sınırını ({limit}) aşıyor")));
        }

        let mut mail = format!("MAIL FROM:<{}>", envelope.from);
        if self.extensions.size.is_some() {
            mail.push_str(&format!(" SIZE={size}"));
        }
        if self.extensions.eight_bit {
            mail.push_str(" BODY=8BITMIME");
        }
        if needs_utf8 {
            mail.push_str(" SMTPUTF8");
        }
        let dsn = envelope.dsn.filter(|_| self.extensions.dsn);
        if let Some(dsn) = dsn {
            mail.push_str(if dsn.return_full { " RET=FULL" } else { " RET=HDRS" });
            if let Some(id) = &envelope.envelope_id {
                mail.push_str(&format!(" ENVID={}", xtext(id)));
            }
        }
        self.require("MAIL FROM", &mail, Reply::is_success).await?;

        let notify = dsn.map(|d| {
            let mut kinds = Vec::new();
            if d.on_success {
                kinds.push("SUCCESS");
            }
            if d.on_failure {
                kinds.push("FAILURE");
            }
            if d.on_delay {
                kinds.push("DELAY");
            }
            if kinds.is_empty() { " NOTIFY=NEVER".to_owned() } else { format!(" NOTIFY={}", kinds.join(",")) }
        });
        let mut report = SendReport::default();
        let mut transient = None;
        for rcpt in &envelope.recipients {
            let line = format!("RCPT TO:<{rcpt}>{}", notify.as_deref().unwrap_or_default());
            let reply = self.command(&line).await?;
            if reply.is_success() {
                report.accepted.push(rcpt.clone());
            } else {
                if reply.is_transient() {
                    transient.get_or_insert_with(|| reply.text());
                }
                report.rejected.push((rcpt.clone(), reply.text()));
            }
        }
        if report.accepted.is_empty() {
            let _ = self.reset().await;
            return Err(match transient {
                Some(text) => DomainError::Network(format!("SMTP alıcılar geçici olarak reddedildi: {text}")),
                None => DomainError::Validation(format!("SMTP tüm alıcıları reddetti: {:?}", report.rejected)),
            });
        }
        if transient.is_some() {
            // Kısmi geçici ret: iletiyi göndermek, yeniden denemede kabul edilenlere
            // ikinci kopya gönderir. Tümünü sonra yeniden dene.
            let _ = self.reset().await;
            return Err(DomainError::Network(format!("SMTP bazı alıcıları geçici olarak reddetti: {:?}", report.rejected)));
        }

        self.require("DATA", "DATA", |r| r.code == 354).await?;
        report.bytes = write_data(&mut message, self.stream.get_mut(), self.io_timeout).await?;
        let done = self.read().await?;
        if !done.is_success() {
            return Err(done.into_error("DATA"));
        }
        report.server_reply = done.text();
        Ok(report)
    }

    /// `QUIT`.
    pub async fn quit(mut self) {
        let _ = self.command("QUIT").await;
        let _ = self.stream.get_mut().shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_extensions() {
        let reply = Reply {
            code: 250,
            lines: vec![
                "mx.example.com Merhaba".into(),
                "SIZE 35882577".into(),
                "8BITMIME".into(),
                "AUTH LOGIN PLAIN xoauth2".into(),
                "DSN".into(),
                "STARTTLS".into(),
            ],
        };
        let ext = Extensions::parse(&reply);
        assert_eq!(ext.size, Some(35_882_577));
        assert!(ext.starttls && ext.eight_bit && ext.dsn && !ext.smtputf8);
        assert_eq!(ext.auth, vec!["LOGIN", "PLAIN", "XOAUTH2"]);
    }

    #[test]
    fn address_and_xtext_rules() {
        assert_eq!(validate_address("deniz@example.com").ok(), Some(false));
        assert_eq!(validate_address("çağrı@örnek.tr").ok(), Some(true));
        assert_eq!(validate_address("").ok(), Some(false), "boş geri dönüş yolu (<>) geçerlidir");
        assert!(validate_address("a@b>\r\nRCPT TO:<x@y").is_err());
        assert!(validate_address("no-at-sign").is_err());
        assert_eq!(xtext("<id+1=x@y>"), "<id+2B1+3Dx@y>");
    }
}
