//! Giden kutusu işçisi: kuyruktaki `send` komutlarını kiralar, iletiyi blob
//! deposundan akış olarak okuyup SMTP ile gönderir ve sonucu kuyruğa bildirir.
//!
//! Sonuç eşlemesi: 4xx ve ağ hataları yeniden denenir (kuyruğun üstel geri
//! çekilmesiyle), 5xx kalıcıdır. Kimlik doğrulama hatasında komut geri
//! alınmaz; işçi durur ve kullanıcının yeniden oturum açmasını bekler.

use super::client::Envelope;
use super::sender::SmtpTransport;
use crate::resilience::{Connectivity, ConnectivityMonitor};
use rustlook_core::ids::AccountId;
use rustlook_core::model::{CommandResult, LeasedCommand, OpKind, SendPayload};
use rustlook_core::ports::MailSyncStore;
use rustlook_core::{DomainError, DomainResult};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// SMTP işçisinin kiraladığı komutlar.
pub const SMTP_OPS: &[OpKind] = &[OpKind::Send];

/// Giden kutusu işçisi.
pub struct OutboxWorker {
    store: Arc<dyn MailSyncStore>,
    transport: Arc<dyn SmtpTransport>,
    account_id: AccountId,
    owner: String,
    wake: Arc<Notify>,
    poll_interval: Duration,
    connectivity: Option<ConnectivityMonitor>,
}

impl std::fmt::Debug for OutboxWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboxWorker").field("owner", &self.owner).finish_non_exhaustive()
    }
}

/// Tek gönderimin sonucu ve işçinin durması gerekip gerekmediği.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    /// Kuyruk sonucu.
    pub result: CommandResult,
    /// Kimlik doğrulama gerekli: işçi durmalı.
    pub auth_required: Option<String>,
}

impl OutboxWorker {
    /// Yeni işçi.
    #[must_use]
    pub fn new(
        store: Arc<dyn MailSyncStore>,
        transport: Arc<dyn SmtpTransport>,
        account_id: AccountId,
        connectivity: Option<ConnectivityMonitor>,
    ) -> Self {
        Self {
            store,
            transport,
            account_id,
            owner: format!("smtp:{account_id}"),
            wake: Arc::new(Notify::new()),
            poll_interval: Duration::from_secs(30),
            connectivity,
        }
    }

    /// Yeni ileti kuyruğa eklendiğinde çağrılacak tetikleyici.
    #[must_use]
    pub fn waker(&self) -> Arc<Notify> {
        Arc::clone(&self.wake)
    }

    /// Tek komutu gönderir.
    pub async fn deliver(&self, command: &LeasedCommand) -> Delivery {
        match self.try_deliver(command).await {
            Ok(report) => {
                if !report.rejected.is_empty() {
                    tracing::warn!(rejected = ?report.rejected, "bazı alıcılar reddedildi; ileti diğerlerine gönderildi");
                }
                Delivery {
                    result: CommandResult::Succeeded {
                        new_remote_uid: None,
                        new_remote_id: None,
                    },
                    auth_required: None,
                }
            }
            Err(DomainError::AuthRequired(message)) => Delivery {
                result: CommandResult::TransientFailure { error: message.clone() },
                auth_required: Some(message),
            },
            Err(error) if error.is_transient() || matches!(error, DomainError::Crypto(_)) => Delivery {
                result: CommandResult::TransientFailure { error: error.to_string() },
                auth_required: None,
            },
            Err(error) => Delivery {
                result: CommandResult::PermanentFailure { error: error.to_string() },
                auth_required: None,
            },
        }
    }

    async fn try_deliver(&self, command: &LeasedCommand) -> DomainResult<super::client::SendReport> {
        let payload: SendPayload = serde_json::from_value(command.payload.clone())
            .map_err(|e| DomainError::Validation(format!("gönderim yükü: {e}")))?;
        let message = self.store.open_blob(payload.raw_blob).await?;
        let envelope = Envelope {
            from: payload.envelope_from,
            recipients: payload.recipients,
            dsn: payload.dsn,
            // Sunucu tarafında tekrarı ayıklamak için kararlı kimlik.
            envelope_id: Some(command.idempotency_key.clone()),
        };
        self.transport.send(&envelope, payload.size_bytes, message).await
    }

    /// Hazır komutların tümünü gönderir.
    ///
    /// # Errors
    /// Depolama hatası veya kimlik doğrulama gerekli.
    pub async fn drain(&self) -> DomainResult<u32> {
        let mut sent = 0;
        loop {
            let leased = self.store.lease_commands(self.account_id, &self.owner, 10, SMTP_OPS).await?;
            if leased.is_empty() {
                return Ok(sent);
            }
            for command in leased {
                let delivery = self.deliver(&command).await;
                let succeeded = matches!(delivery.result, CommandResult::Succeeded { .. });
                self.store.complete_command(command.id, &self.owner, delivery.result).await?;
                if let Some(message) = delivery.auth_required {
                    return Err(DomainError::AuthRequired(message));
                }
                if succeeded {
                    sent += 1;
                }
            }
        }
    }

    /// İptal edilene veya kimlik doğrulama gerekene kadar çalışır.
    ///
    /// # Errors
    /// Kimlik doğrulama gerekli veya depolama kapandı.
    pub async fn run(self, cancel: CancellationToken) -> DomainResult<()> {
        loop {
            let online = self.connectivity.as_ref().is_none_or(|m| m.current() != Connectivity::Offline);
            if online {
                match self.drain().await {
                    Ok(_) => {}
                    Err(DomainError::AuthRequired(message)) => return Err(DomainError::AuthRequired(message)),
                    Err(DomainError::Shutdown(what)) => return Err(DomainError::Shutdown(what)),
                    Err(error) => tracing::warn!(%error, "giden kutusu turu başarısız"),
                }
            }
            tokio::select! {
                () = cancel.cancelled() => return Ok(()),
                () = self.wake.notified() => {}
                () = tokio::time::sleep(self.poll_interval) => {}
            }
        }
    }
}
