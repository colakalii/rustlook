//! Davet yanıtlarının gönderimi (iMIP, RFC 6047).
//!
//! [`ItipService::respond`] durumu kaydeder ve `REPLY`'ı üretir; burada
//! düzenleyene e-posta olarak gönderilir ve giden kutusu üzerinden
//! Gönderilmiş Öğeler'e kaydedilir. Hesap, yanıt **öncesinde** belirlenir:
//! reddedilen toplantı (Outlook gibi) takvimden silindiği için sonradan
//! okunamaz.

use super::compose::{self, Sender};
use super::outbox::{Outbox, Outgoing};
use rustlook_core::ids::{EventId, MessageId};
use rustlook_core::ports::{BoxedAsyncRead, Clock};
use rustlook_core::{DomainError, DomainResult};
use pim_core::itip::{ItipResponse, ItipService, Response};
use pim_core::store;
use std::sync::Arc;
use storage_sync::Storage;

/// Gönderilmiş yanıt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentReply {
    /// Üretilen yanıt.
    pub response: ItipResponse,
    /// Giden kutusundaki ileti.
    pub message_id: MessageId,
}

/// Davet yanıtı gönderici.
pub struct ItipSender {
    storage: Arc<Storage>,
    itip: ItipService,
    outbox: Arc<Outbox>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for ItipSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ItipSender").finish_non_exhaustive()
    }
}

impl ItipSender {
    /// Yeni gönderici.
    #[must_use]
    pub fn new(storage: Arc<Storage>, itip: ItipService, outbox: Arc<Outbox>, clock: Arc<dyn Clock>) -> Self {
        Self { storage, itip, outbox, clock }
    }

    /// Davete yanıt verir ve düzenleyene gönderir.
    ///
    /// # Errors
    /// Etkinlik/düzenleyen yoksa, hesap bulunamazsa veya kuyruk hatası.
    pub async fn respond_and_send(&self, event_id: EventId, response: Response, comment: Option<&str>) -> DomainResult<SentReply> {
        let event = store::load_event(&self.storage, event_id)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "calendar_event", id: event_id.to_string() })?;
        let (account_id, _) = store::calendar_info(&self.storage, event.calendar_id).await?;
        let account = self
            .storage
            .read()
            .account(account_id)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "account", id: account_id.to_string() })?;
        let reply = self.itip.respond(event_id, response, comment).await?;
        let sender = Sender { name: account.display_name, address: account.email_address };
        let raw = compose::itip_reply(&sender, &reply, comment, self.clock.now_ms())?;
        let raw: BoxedAsyncRead = Box::pin(std::io::Cursor::new(raw));
        let to = reply.to.trim_start_matches("mailto:").trim_start_matches("MAILTO:").to_owned();
        let message_id = self.outbox.submit(Outgoing { account_id, raw, recipients: vec![to], bcc: Vec::new() }).await?;
        Ok(SentReply { response: reply, message_id })
    }
}
