//! IMAP bağlantısı ve oturum açma: selam, zorunlu `STARTTLS`, `LOGIN` veya
//! `AUTHENTICATE XOAUTH2`, yetenekler ve `ENABLE QRESYNC`.

use super::client::{AsyncImapSession, imap_err};
use super::session::{ImapCapabilities, ImapConnect, ImapSession};
use crate::auth::{Credentials, sasl};
use crate::net::{BoxedIo, Connector, Endpoint, Security};
use async_imap::imap_proto::{Response, Status};
use rustlook_core::{DomainError, DomainResult};
use zeroize::Zeroizing;

/// XOAUTH2 doğrulayıcısı: ilk sorguya token'ı, hata ayrıntısı içeren ikinci
/// sorguya boş yanıtı verir (sunucu ardından `NO` döner).
struct XOAuth2 {
    message: Option<Zeroizing<Vec<u8>>>,
}

impl async_imap::Authenticator for XOAuth2 {
    type Response = Zeroizing<Vec<u8>>;

    fn process(&mut self, _challenge: &[u8]) -> Self::Response {
        self.message.take().unwrap_or_default()
    }
}

/// async-imap tabanlı oturum fabrikası.
#[derive(Debug, Clone)]
pub struct AsyncImapConnector {
    connector: Connector,
    endpoint: Endpoint,
    credentials: Credentials,
}

impl AsyncImapConnector {
    /// Yeni fabrika.
    #[must_use]
    pub const fn new(connector: Connector, endpoint: Endpoint, credentials: Credentials) -> Self {
        Self {
            connector,
            endpoint,
            credentials,
        }
    }

    async fn read_greeting(client: &mut async_imap::Client<BoxedIo>) -> DomainResult<()> {
        let greeting = client
            .read_response()
            .await
            .map_err(|e| DomainError::Network(format!("IMAP selamı: {e}")))?
            .ok_or_else(|| DomainError::Network("IMAP sunucusu selam vermeden kapattı".into()))?;
        match greeting.parsed() {
            Response::Data {
                status: Status::Ok | Status::PreAuth,
                ..
            } => Ok(()),
            Response::Data { outcome, .. } => Err(DomainError::Network(format!(
                "IMAP sunucusu bağlantıyı reddetti: {}",
                outcome.information.as_deref().unwrap_or_default()
            ))),
            _ => Err(DomainError::Integrity("IMAP selamı anlaşılamadı".into())),
        }
    }

    async fn open(&self) -> DomainResult<AsyncImapSession> {
        let io = self.connector.connect(&self.endpoint).await?;
        let mut client = async_imap::Client::new(io);
        Self::read_greeting(&mut client).await?;
        if self.endpoint.security == Security::StartTls {
            client
                .run_command_and_check_ok("STARTTLS", None)
                .await
                .map_err(|e| match imap_err("STARTTLS")(e) {
                    // Sunucu STARTTLS desteklemiyor: düz metne düşülmez.
                    DomainError::Validation(m) => DomainError::Crypto(format!("STARTTLS kullanılamıyor: {m}")),
                    other => other,
                })?;
            let plain = client.into_inner();
            let tls: BoxedIo = Box::new(self.connector.tls(plain, &self.endpoint.host).await?);
            client = async_imap::Client::new(tls);
        }

        let mut session = match &self.credentials {
            Credentials::Password { username, password } => client
                .login(username, password.expose_text()?)
                .await
                .map_err(|(e, _)| auth_err(e))?,
            Credentials::OAuth2 { username, tokens } => {
                let token = tokens.access_token().await?;
                let message = sasl::xoauth2_message(username, &token)?;
                match client.authenticate("XOAUTH2", XOAuth2 { message: Some(message) }).await {
                    Ok(session) => session,
                    Err((e, _)) => {
                        // Token reddedildi: bir sonraki denemede yenilensin.
                        tokens.invalidate().await;
                        return Err(auth_err(e));
                    }
                }
            }
        };

        let raw_caps = session.capabilities().await.map_err(imap_err("CAPABILITY"))?;
        let mut caps = ImapCapabilities {
            condstore: raw_caps.has_str("CONDSTORE") || raw_caps.has_str("QRESYNC"),
            qresync: false,
            idle: raw_caps.has_str("IDLE"),
            move_command: raw_caps.has_str("MOVE"),
            uidplus: raw_caps.has_str("UIDPLUS"),
        };
        if raw_caps.has_str("QRESYNC") && raw_caps.has_str("ENABLE") {
            match session.run_command_and_check_ok("ENABLE QRESYNC").await {
                Ok(()) => caps.qresync = true,
                Err(error) => tracing::warn!(%error, "QRESYNC etkinleştirilemedi; CONDSTORE ile devam"),
            }
        }
        tracing::debug!(?caps, "IMAP oturumu açıldı");
        Ok(AsyncImapSession::new(session, caps, self.connector.config().io_timeout))
    }
}

fn auth_err(error: async_imap::error::Error) -> DomainError {
    match error {
        async_imap::error::Error::No(text) | async_imap::error::Error::Bad(text) => {
            DomainError::AuthRequired(format!("IMAP oturum açma reddedildi: {text}"))
        }
        other => imap_err("oturum açma")(other),
    }
}

#[async_trait::async_trait]
impl ImapConnect for AsyncImapConnector {
    async fn connect(&self) -> DomainResult<Box<dyn ImapSession>> {
        let config = self.connector.config();
        let budget = config.connect_timeout.saturating_add(config.io_timeout);
        let session = tokio::time::timeout(budget, self.open())
            .await
            .map_err(|_| DomainError::Network(format!("{} IMAP oturumu zaman aşımına uğradı", self.endpoint.host)))??;
        Ok(Box::new(session))
    }
}
