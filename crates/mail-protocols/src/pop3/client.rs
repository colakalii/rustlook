//! [`Pop3Session`] portunun TCP/TLS üzerindeki uygulaması (RFC 1939, 2449,
//! 2595 STLS, 5034 SASL).
//!
//! Performans: sunucu `PIPELINING` sunuyorsa `RETR`/`DELE` komutları tek
//! yazımda gönderilir, yanıtlar sırayla okunur; her ileti için ağ gidiş-dönüş
//! süresi bir kez ödenir. İletiler satır satır değil, okuma tamponu boyutunda
//! nokta-çözülerek doğrudan şifreli blob deposuna akar.

use super::session::{Pop3Capabilities, Pop3Connect, Pop3Listing, Pop3Session, Retrieved};
use super::wire::{self, Status};
use crate::auth::{Credentials, sasl};
use crate::ingest::blob_sink::{finish_blob_writer, spawn_blob_writer};
use crate::net::{BoxedIo, Connector, Endpoint, Security};
use rustlook_core::ports::MailSyncStore;
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use zeroize::Zeroizing;

/// Okuma tamponu: büyük iletilerde sistem çağrısı sayısını azaltır.
const READ_BUFFER: usize = 256 * 1024;

/// Kimliği doğrulanmış POP3 bağlantısı.
pub struct Pop3Connection {
    stream: BufReader<BoxedIo>,
    caps: Pop3Capabilities,
    io_timeout: Duration,
    /// Akış yarıda kaldı: bağlantı artık güvenilir değil.
    broken: bool,
}

impl std::fmt::Debug for Pop3Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pop3Connection")
            .field("caps", &self.caps)
            .field("broken", &self.broken)
            .finish_non_exhaustive()
    }
}

fn parse_capabilities(lines: &[String]) -> Pop3Capabilities {
    let mut caps = Pop3Capabilities::default();
    for line in lines {
        let mut words = line.split_ascii_whitespace();
        let Some(name) = words.next() else { continue };
        match name.to_ascii_uppercase().as_str() {
            "UIDL" => caps.uidl = true,
            "PIPELINING" => caps.pipelining = true,
            "TOP" => caps.top = true,
            "USER" => caps.user = true,
            "STLS" => caps.stls = true,
            "SASL" => caps.sasl = words.map(str::to_ascii_uppercase).collect(),
            _ => {}
        }
    }
    caps
}

fn parse_number(text: Option<&str>, what: &str) -> DomainResult<u64> {
    text.and_then(|t| t.parse().ok())
        .ok_or_else(|| DomainError::Integrity(format!("POP3 {what} satırı bozuk")))
}

impl Pop3Connection {
    /// Bağlanır, gerekirse STLS ile şifreler ve oturum açar.
    ///
    /// # Errors
    /// Ağ/TLS hatası, kimlik reddi ([`DomainError::AuthRequired`]) veya
    /// STLS istenip sunulmaması ([`DomainError::Crypto`]).
    pub async fn open(connector: &Connector, endpoint: &Endpoint, credentials: &Credentials) -> DomainResult<Self> {
        let io_timeout = connector.config().io_timeout;
        let io = connector.connect(endpoint).await?;
        let mut conn = Self {
            stream: BufReader::with_capacity(READ_BUFFER, io),
            caps: Pop3Capabilities::default(),
            io_timeout,
            broken: false,
        };
        conn.status("selam").await?;
        conn.caps = conn.capa().await?;
        if endpoint.security == Security::StartTls {
            conn.write_line("STLS").await?;
            conn.status("STLS")
                .await
                .map_err(|e| DomainError::Crypto(format!("POP3 sunucusu STLS sunmuyor; şifresiz bağlanılmaz: {e}")))?;
            // STLS'ten sonra tamponda veri kalmışsa bu bir enjeksiyon girişimidir.
            if !conn.stream.buffer().is_empty() {
                return Err(DomainError::Crypto("STLS sonrasında beklenmeyen düz metin veri".into()));
            }
            let plain = conn.stream.into_inner();
            let tls: BoxedIo = Box::new(connector.tls(plain, &endpoint.host).await?);
            conn.stream = BufReader::with_capacity(READ_BUFFER, tls);
            conn.caps = conn.capa().await?;
        }
        conn.authenticate(credentials).await?;
        // RFC 2449: yetenekler oturum açıldıktan sonra değişebilir (ör. PIPELINING).
        conn.caps = conn.capa().await?;
        Ok(conn)
    }

    /// Satırı yazar. Satır kopyalanmaz (parola içeren satırlar `Zeroizing`'de kalır).
    async fn write_line(&mut self, line: &str) -> DomainResult<()> {
        self.write_parts(line.as_bytes(), b"\r\n").await
    }

    async fn write_raw(&mut self, bytes: &[u8]) -> DomainResult<()> {
        self.write_parts(bytes, b"").await
    }

    async fn write_parts(&mut self, first: &[u8], second: &[u8]) -> DomainResult<()> {
        let io = async {
            let stream = self.stream.get_mut();
            stream.write_all(first).await?;
            stream.write_all(second).await?;
            stream.flush().await
        };
        tokio::time::timeout(self.io_timeout, io)
            .await
            .map_err(|_| DomainError::Network("POP3 yazma zaman aşımı".into()))?
            .map_err(|e| DomainError::Network(format!("POP3 yazma: {e}")))
    }

    async fn status(&mut self, context: &str) -> DomainResult<String> {
        wire::read_status(&mut self.stream, self.io_timeout).await?.into_result(context)
    }

    async fn command(&mut self, context: &str, line: &str) -> DomainResult<String> {
        self.write_line(line).await?;
        self.status(context).await
    }

    async fn capa(&mut self) -> DomainResult<Pop3Capabilities> {
        self.write_line("CAPA").await?;
        match wire::read_status(&mut self.stream, self.io_timeout).await? {
            Status::Ok(_) => Ok(parse_capabilities(&wire::read_list(&mut self.stream, self.io_timeout).await?)),
            // RFC 1939 sunucusu: CAPA yok; USER ve UIDL denenir.
            _ => Ok(Pop3Capabilities {
                uidl: true,
                user: true,
                ..Pop3Capabilities::default()
            }),
        }
    }

    async fn authenticate(&mut self, credentials: &Credentials) -> DomainResult<()> {
        let supports = |m: &str| self.caps.sasl.iter().any(|a| a == m);
        match credentials {
            Credentials::Password { username, password } if supports("PLAIN") => {
                let message = sasl::plain_message(username, password)?;
                let line = Zeroizing::new(format!("AUTH PLAIN {}", sasl::encode(&message).as_str()));
                self.write_line(&line).await?;
                self.auth_status().await
            }
            Credentials::Password { username, password } => {
                if username.bytes().any(|b| b == b'\r' || b == b'\n' || b == b' ') {
                    return Err(DomainError::Validation("POP3 kullanıcı adı geçersiz karakter içeriyor".into()));
                }
                let pass = std::str::from_utf8(password.expose())
                    .map_err(|_| DomainError::Validation("POP3 parolası UTF-8 değil".into()))?;
                if pass.contains(['\r', '\n']) {
                    return Err(DomainError::Validation("POP3 parolası satır sonu içeremez".into()));
                }
                self.write_line(&format!("USER {username}")).await?;
                self.auth_status().await?;
                let line = Zeroizing::new(format!("PASS {pass}"));
                self.write_line(&line).await?;
                self.auth_status().await
            }
            Credentials::OAuth2 { username, tokens } => {
                if !supports("XOAUTH2") {
                    return Err(DomainError::Validation("POP3 sunucusu XOAUTH2 sunmuyor".into()));
                }
                let token = tokens.access_token().await?;
                let message = sasl::xoauth2_message(username, &token)?;
                let line = Zeroizing::new(format!("AUTH XOAUTH2 {}", sasl::encode(&message).as_str()));
                self.write_line(&line).await?;
                let result = self.auth_status().await;
                if result.is_err() {
                    tokens.invalidate().await;
                }
                result
            }
        }
    }

    /// Kimlik doğrulama yanıtı. SASL hata ayrıntısı (`+ <base64>`) boş satırla kapatılır.
    async fn auth_status(&mut self) -> DomainResult<()> {
        let mut status = wire::read_status(&mut self.stream, self.io_timeout).await?;
        if matches!(status, Status::Continue(_)) {
            self.write_line("").await?;
            status = wire::read_status(&mut self.stream, self.io_timeout).await?;
        }
        match status {
            Status::Ok(_) => Ok(()),
            Status::Err(text) => match wire::err_to_domain("oturum açma", &text) {
                // Kodsuz -ERR oturum açmada kimlik reddidir.
                DomainError::Validation(_) => Err(DomainError::AuthRequired(format!("POP3 oturum açma reddedildi: {text}"))),
                other => Err(other),
            },
            Status::Continue(_) => Err(DomainError::AuthRequired("POP3 SASL yanıtı tamamlanmadı".into())),
        }
    }

    fn ensure_usable(&self) -> DomainResult<()> {
        if self.broken {
            Err(DomainError::Network("POP3 bağlantısı yarıda kaldı; yeniden bağlanılmalı".into()))
        } else {
            Ok(())
        }
    }

    /// Aynı komutu birden çok numara için gönderir: `PIPELINING` varsa tek yazımda.
    async fn send_batch(&mut self, verb: &str, msgnos: &[u32]) -> DomainResult<()> {
        if self.caps.pipelining {
            let mut batch = String::with_capacity(msgnos.len() * 12);
            for n in msgnos {
                batch.push_str(&format!("{verb} {n}\r\n"));
            }
            self.write_raw(batch.as_bytes()).await
        } else {
            Ok(())
        }
    }

    async fn retrieve_one(&mut self, msgno: u32, store: &Arc<dyn MailSyncStore>) -> DomainResult<DomainResult<rustlook_core::model::BlobRef>> {
        if !self.caps.pipelining {
            self.write_line(&format!("RETR {msgno}")).await?;
        }
        match wire::read_status(&mut self.stream, self.io_timeout).await? {
            Status::Ok(_) => {}
            Status::Err(text) => return Ok(Err(wire::err_to_domain("RETR", &text))),
            Status::Continue(text) => return Err(DomainError::Integrity(format!("POP3 RETR: beklenmeyen yanıt {text}"))),
        }
        let mut writer = spawn_blob_writer(Arc::clone(store));
        if let Err(error) = wire::copy_multiline(&mut self.stream, &mut writer, self.io_timeout).await {
            self.broken = true;
            return Err(error);
        }
        Ok(finish_blob_writer(writer).await)
    }
}

#[async_trait::async_trait]
impl Pop3Session for Pop3Connection {
    fn capabilities(&self) -> &Pop3Capabilities {
        &self.caps
    }

    async fn listing(&mut self) -> DomainResult<Vec<Pop3Listing>> {
        self.ensure_usable()?;
        self.command("UIDL", "UIDL").await?;
        let uidls = wire::read_list(&mut self.stream, self.io_timeout).await?;
        self.command("LIST", "LIST").await?;
        let sizes = wire::read_list(&mut self.stream, self.io_timeout).await?;
        let mut size_of = HashMap::with_capacity(sizes.len());
        for line in &sizes {
            let mut words = line.split_ascii_whitespace();
            let msgno = parse_number(words.next(), "LIST")?;
            size_of.insert(msgno, parse_number(words.next(), "LIST")?);
        }
        uidls
            .iter()
            .map(|line| {
                let mut words = line.split_ascii_whitespace();
                let msgno = parse_number(words.next(), "UIDL")?;
                let uidl = words
                    .next()
                    .ok_or_else(|| DomainError::Integrity("POP3 UIDL satırı bozuk".into()))?;
                Ok(Pop3Listing {
                    msgno: u32::try_from(msgno).map_err(|_| DomainError::Integrity("POP3 ileti numarası aralık dışı".into()))?,
                    uidl: uidl.to_owned(),
                    size: size_of.get(&msgno).copied().unwrap_or(0),
                })
            })
            .collect()
    }

    async fn retrieve(&mut self, msgnos: &[u32], store: &Arc<dyn MailSyncStore>) -> DomainResult<Retrieved> {
        self.ensure_usable()?;
        self.send_batch("RETR", msgnos).await?;
        let mut out = Vec::with_capacity(msgnos.len());
        for &msgno in msgnos {
            match self.retrieve_one(msgno, store).await {
                Ok(result) => out.push(result),
                Err(error) => {
                    // Boru hattındaki kalan yanıtlar okunmadı: bağlantı senkron değil.
                    // O ana kadar inenler korunur; kalanlar sonuç listesinde yer almaz.
                    self.broken = true;
                    out.push(Err(error));
                    return Ok(out);
                }
            }
        }
        Ok(out)
    }

    async fn header_dates(&mut self, msgnos: &[u32]) -> DomainResult<Vec<Option<i64>>> {
        self.ensure_usable()?;
        if !self.caps.top {
            return Err(DomainError::Validation("POP3 sunucusu TOP desteklemiyor".into()));
        }
        if self.caps.pipelining {
            let mut batch = String::with_capacity(msgnos.len() * 14);
            for n in msgnos {
                batch.push_str(&format!("TOP {n} 0\r\n"));
            }
            self.write_raw(batch.as_bytes()).await?;
        }
        let mut out = Vec::with_capacity(msgnos.len());
        for &msgno in msgnos {
            if !self.caps.pipelining {
                self.write_line(&format!("TOP {msgno} 0")).await?;
            }
            let result = async {
                match wire::read_status(&mut self.stream, self.io_timeout).await? {
                    Status::Ok(_) => {}
                    Status::Err(_) => return Ok(None),
                    Status::Continue(text) => return Err(DomainError::Integrity(format!("POP3 TOP: beklenmeyen yanıt {text}"))),
                }
                let mut headers = Vec::with_capacity(4096);
                wire::copy_multiline(&mut self.stream, &mut headers, self.io_timeout).await?;
                Ok(parser_engine::mime::header_date(&headers))
            }
            .await;
            match result {
                Ok(date) => out.push(date),
                Err(error) => {
                    self.broken = true;
                    return Err(error);
                }
            }
        }
        Ok(out)
    }

    async fn discard(&mut self, msgnos: &[u32]) -> DomainResult<()> {
        self.ensure_usable()?;
        self.send_batch("RETR", msgnos).await?;
        for &msgno in msgnos {
            if !self.caps.pipelining {
                self.write_line(&format!("RETR {msgno}")).await?;
            }
            let result = async {
                match wire::read_status(&mut self.stream, self.io_timeout).await? {
                    Status::Ok(_) => {}
                    Status::Err(_) => return Ok(()),
                    Status::Continue(text) => return Err(DomainError::Integrity(format!("POP3 RETR: beklenmeyen yanıt {text}"))),
                }
                wire::copy_multiline(&mut self.stream, &mut tokio::io::sink(), self.io_timeout).await.map(|_| ())
            }
            .await;
            if let Err(error) = result {
                self.broken = true;
                return Err(error);
            }
        }
        Ok(())
    }

    async fn delete(&mut self, msgnos: &[u32]) -> DomainResult<()> {
        self.ensure_usable()?;
        self.send_batch("DELE", msgnos).await?;
        let mut first_error = None;
        for &msgno in msgnos {
            if !self.caps.pipelining {
                self.write_line(&format!("DELE {msgno}")).await?;
            }
            if let Status::Err(text) = wire::read_status(&mut self.stream, self.io_timeout).await? {
                first_error.get_or_insert_with(|| wire::err_to_domain("DELE", &text));
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    async fn quit(&mut self) -> DomainResult<()> {
        self.ensure_usable()?;
        self.command("QUIT", "QUIT").await.map(|_| ())
    }
}

/// Oturum fabrikası.
pub struct Pop3Connector {
    connector: Connector,
    endpoint: Endpoint,
    credentials: Credentials,
}

impl std::fmt::Debug for Pop3Connector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pop3Connector")
            .field("host", &self.endpoint.host)
            .field("port", &self.endpoint.port)
            .finish_non_exhaustive()
    }
}

impl Pop3Connector {
    /// Yeni fabrika.
    #[must_use]
    pub const fn new(connector: Connector, endpoint: Endpoint, credentials: Credentials) -> Self {
        Self {
            connector,
            endpoint,
            credentials,
        }
    }
}

#[async_trait::async_trait]
impl Pop3Connect for Pop3Connector {
    async fn connect(&self) -> DomainResult<Box<dyn Pop3Session>> {
        let connection = Pop3Connection::open(&self.connector, &self.endpoint, &self.credentials).await?;
        Ok(Box::new(connection))
    }
}
