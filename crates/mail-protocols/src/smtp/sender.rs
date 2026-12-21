//! Gönderim portu ve bağlantıyı yeniden kullanan üretim uygulaması.

use super::client::{Envelope, SendReport, SmtpConnection};
use crate::auth::Credentials;
use crate::net::{Connector, Endpoint};
use crate::resilience::RateLimiter;
use rustlook_core::DomainResult;
use rustlook_core::ports::BoxedAsyncRead;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::Instant;

/// İleti gönderme portu (testlerde sahte uygulanır).
#[async_trait::async_trait]
pub trait SmtpTransport: Send + Sync + 'static {
    /// İletiyi akış olarak gönderir.
    async fn send(&self, envelope: &Envelope, size: u64, message: BoxedAsyncRead) -> DomainResult<SendReport>;
}

/// Tek bağlantılık havuz: art arda gönderimler aynı oturumu (`RSET` ile)
/// kullanır; boşta kalan bağlantı kapatılır.
pub struct SmtpSender {
    connector: Connector,
    endpoint: Endpoint,
    credentials: Credentials,
    limiter: Option<Arc<RateLimiter>>,
    idle_timeout: Duration,
    pooled: Mutex<Option<(SmtpConnection, Instant)>>,
}

impl std::fmt::Debug for SmtpSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpSender").field("endpoint", &self.endpoint).finish_non_exhaustive()
    }
}

impl SmtpSender {
    /// Yeni gönderici. `limiter`, sunucunun gönderim kotasını aşmamak içindir.
    #[must_use]
    pub fn new(connector: Connector, endpoint: Endpoint, credentials: Credentials, limiter: Option<Arc<RateLimiter>>) -> Self {
        Self {
            connector,
            endpoint,
            credentials,
            limiter,
            idle_timeout: Duration::from_secs(60),
            pooled: Mutex::new(None),
        }
    }

    async fn checkout(&self, slot: &mut Option<(SmtpConnection, Instant)>) -> DomainResult<SmtpConnection> {
        if let Some((mut conn, last_used)) = slot.take() {
            if last_used.elapsed() < self.idle_timeout && conn.reset().await.is_ok() {
                return Ok(conn);
            }
            conn.quit().await;
        }
        SmtpConnection::open(&self.connector, &self.endpoint, &self.credentials).await
    }
}

#[async_trait::async_trait]
impl SmtpTransport for SmtpSender {
    async fn send(&self, envelope: &Envelope, size: u64, message: BoxedAsyncRead) -> DomainResult<SendReport> {
        if let Some(limiter) = &self.limiter {
            limiter.acquire().await;
        }
        // Gönderimler sıralıdır; bağlantı kilit altında tutulur.
        let mut slot = self.pooled.lock().await;
        let mut conn = self.checkout(&mut slot).await?;
        match conn.send(envelope, size, message).await {
            Ok(report) => {
                *slot = Some((conn, Instant::now()));
                Ok(report)
            }
            Err(error) => {
                // Durumu belirsiz bağlantı yeniden kullanılmaz.
                conn.quit().await;
                Err(error)
            }
        }
    }
}
