//! Giden kutusu: uygulamanın ürettiği iletileri (iTIP yanıtı, kural iletmesi,
//! otomatik yanıt, kullanıcı gönderimi) kuyruğa koyar.
//!
//! İleti önce blob deposuna akışla yazılır, ayrıştırılıp hesabın Giden Kutusu
//! klasörüne eklenir ve `send` komutu kuyruğa girer. Gönderim işçisi (SMTP,
//! Graph, EWS) iletiyi yolladığında depolama onu Gönderilmiş Öğeler'e taşır;
//! IMAP hesaplarında sunucudaki Gönderilmiş klasörüne `APPEND` de kuyruğa
//! girer. Giden/Gönderilmiş klasörü olmayan hesapta (ör. POP3) yerel klasörler
//! oluşturulur.

use mail_protocols::ingest::{RemoteMeta, parse_stored};
use rustlook_core::ids::{AccountId, FolderId, MessageId};
use rustlook_core::model::{AccountKind, FolderRole, MessageFlags, NewCommand, NewFolder, OpKind, SendPayload, TargetKind};
use rustlook_core::ports::{BoxedAsyncRead, Clock, MailSyncStore};
use rustlook_core::{DomainError, DomainResult};
use parser_engine::ParseLimits;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use storage_sync::Storage;
use tokio::sync::Notify;

/// Gönderilecek ileti.
pub struct Outgoing {
    /// Gönderen hesap.
    pub account_id: AccountId,
    /// Ham RFC 5322 ileti (Bcc başlığı olmadan).
    pub raw: BoxedAsyncRead,
    /// Zarf alıcıları (To + Cc; Bcc ayrıca).
    pub recipients: Vec<String>,
    /// Gizli alıcılar.
    pub bcc: Vec<String>,
}

impl std::fmt::Debug for Outgoing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outgoing").field("account_id", &self.account_id).field("recipients", &self.recipients).finish_non_exhaustive()
    }
}

/// Giden kutusu hizmeti.
pub struct Outbox {
    storage: Arc<Storage>,
    clock: Arc<dyn Clock>,
    limits: ParseLimits,
    wakers: Mutex<HashMap<AccountId, Arc<Notify>>>,
}

impl std::fmt::Debug for Outbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outbox").finish_non_exhaustive()
    }
}

impl Outbox {
    /// Yeni hizmet.
    #[must_use]
    pub fn new(storage: Arc<Storage>, clock: Arc<dyn Clock>) -> Self {
        Self { storage, clock, limits: ParseLimits::default(), wakers: Mutex::new(HashMap::new()) }
    }

    /// Hesabın gönderim işçisinin tetikleyicisini kaydeder.
    pub fn register_waker(&self, account: AccountId, waker: Arc<Notify>) {
        self.wakers.lock().unwrap_or_else(PoisonError::into_inner).insert(account, waker);
    }

    /// İletiyi kuyruğa koyar; Giden Kutusu'ndaki kimliğini döndürür.
    ///
    /// # Errors
    /// Hesap yoksa, alıcı yoksa veya depolama hatası.
    pub async fn submit(&self, outgoing: Outgoing) -> DomainResult<MessageId> {
        let Outgoing { account_id, raw, recipients, bcc } = outgoing;
        let account = self
            .storage
            .read()
            .account(account_id)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "account", id: account_id.to_string() })?;
        let mut envelope: Vec<String> = recipients.iter().chain(&bcc).map(|a| a.trim().to_owned()).filter(|a| !a.is_empty()).collect();
        envelope.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        if envelope.is_empty() {
            return Err(DomainError::Validation("ileti için en az bir alıcı gerekli".into()));
        }
        let outbox = self.folder(account_id, FolderRole::Outbox, "Giden Kutusu").await?;
        let sent = self.folder(account_id, FolderRole::Sent, "Gönderilmiş Öğeler").await?;
        let store: Arc<dyn MailSyncStore> = Arc::clone(&self.storage) as Arc<dyn MailSyncStore>;
        let blob = store.store_blob(raw).await?;
        let flags = MessageFlags { read: true, ..MessageFlags::default() };
        let meta = RemoteMeta { uid: 0, flags, modseq: None, received_at: Some(self.clock.now_ms()), size: blob.size_plain };
        let mut message = parse_stored(&store, &blob, meta, &self.limits, self.clock.now_ms()).await?;
        message.id = MessageId::new();
        message.remote_uid = None;
        message.remote_id = None;
        let ids = self.storage.writer().ingest_messages(account_id, outbox, vec![message]).await?;
        let id = ids.first().copied().ok_or_else(|| DomainError::Integrity("giden ileti yazılamadı".into()))?;
        let payload = SendPayload {
            raw_blob: blob.hash,
            size_bytes: blob.size_plain,
            envelope_from: account.email_address.clone(),
            recipients: envelope,
            dsn: None,
            sent_folder: Some(sent),
            append_to_server: account.kind == AccountKind::ImapSmtp,
            bcc,
        };
        self.storage
            .writer()
            .enqueue_command(NewCommand {
                account_id,
                op_kind: OpKind::Send,
                target_kind: TargetKind::Message,
                target_id: id.as_uuid(),
                payload: serde_json::to_value(&payload).map_err(|e| DomainError::Integrity(format!("gönderim yükü: {e}")))?,
                rollback: None,
                idempotency_key: Some(format!("send:{id}")),
                coalesce_key: None,
                depends_on: None,
                base_revision: None,
            })
            .await?;
        if let Some(waker) = self.wakers.lock().unwrap_or_else(PoisonError::into_inner).get(&account_id) {
            waker.notify_one();
        }
        Ok(id)
    }

    /// Roldeki klasör; yoksa yerel klasör oluşturur.
    async fn folder(&self, account: AccountId, role: FolderRole, name: &str) -> DomainResult<FolderId> {
        if let Some(id) = self.storage.read().folder_by_role(account, role).await? {
            return Ok(id);
        }
        let id = FolderId::new();
        self.storage
            .writer()
            .upsert_folder(NewFolder { id, account_id: account, parent_id: None, remote_id: None, name: name.to_owned(), role })
            .await?;
        Ok(id)
    }
}
