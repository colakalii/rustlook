//! Kural yan etkileri: depolamanın kendisinin uygulayamadığı eylemler
//! (iletme, otomatik yanıt, bildirim, kopyalama).
//!
//! `RuleDispatcher` bu eylemleri içeren planları kanala koyar; [`RuleEffects`]
//! onları yürütür. Her eylem bağımsızdır: biri başarısız olursa diğerleri
//! yine denenir ve hata rapora yazılır. Üretilen iletiler kural işareti ve
//! RFC 3834 başlıklarını taşır; böylece kendi kurallarımız veya karşı tarafın
//! otomatik yanıtlayıcısı döngüye girmez.

use super::compose::{self, Sender};
use super::outbox::{Outbox, Outgoing};
use mail_protocols::ingest::{RemoteMeta, ingest_full};
use rustlook_core::ids::{FolderId, MessageId, RuleId};
use rustlook_core::model::{AccountKind, AppendPayload, MessageFlags, NewCommand, OpKind, TargetKind};
use rustlook_core::ports::{BoxedAsyncRead, Clock, MailSyncStore};
use rustlook_core::{DomainError, DomainResult};
use parser_engine::ParseLimits;
use rules_engine::{ActionPlan, RuleAction};
use std::sync::Arc;
use storage_sync::Storage;
use storage_sync::db::account_reads::MessageEnvelope;
use tokio::io::AsyncReadExt as _;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Masaüstü bildirimi.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Notification {
    /// İleti.
    pub message_id: MessageId,
    /// Başlık (gönderen).
    pub title: String,
    /// Metin (kuralın metni veya konu).
    pub body: String,
}

/// Bildirim gösterici (Tauri'de işletim sistemi bildirimi; testlerde sahte).
pub trait Notifier: Send + Sync + 'static {
    /// Bildirimi gösterir.
    fn notify(&self, notification: Notification);
}

/// Yürütülen eylemlerin raporu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectReport {
    /// Kuyruğa konan iletmeler.
    pub forwarded: u32,
    /// Kuyruğa konan otomatik yanıtlar.
    pub auto_replied: u32,
    /// Gösterilen bildirimler.
    pub notified: u32,
    /// Kopyalar.
    pub copied: u32,
    /// Başarısız eylemler: (kural, hata).
    pub failures: Vec<(RuleId, String)>,
}

/// Kural yan etkisi yürütücüsü.
pub struct RuleEffects {
    storage: Arc<Storage>,
    outbox: Arc<Outbox>,
    notifier: Arc<dyn Notifier>,
    clock: Arc<dyn Clock>,
    limits: ParseLimits,
}

impl std::fmt::Debug for RuleEffects {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuleEffects").finish_non_exhaustive()
    }
}

impl RuleEffects {
    /// Yeni yürütücü.
    #[must_use]
    pub fn new(storage: Arc<Storage>, outbox: Arc<Outbox>, notifier: Arc<dyn Notifier>, clock: Arc<dyn Clock>) -> Self {
        Self { storage, outbox, notifier, clock, limits: ParseLimits::default() }
    }

    /// Kanal kapanana veya iptal edilene kadar planları yürütür.
    pub async fn run(self, mut plans: mpsc::Receiver<ActionPlan>, cancel: CancellationToken) {
        loop {
            let plan = tokio::select! {
                () = cancel.cancelled() => return,
                plan = plans.recv() => plan,
            };
            let Some(plan) = plan else { return };
            let report = self.execute(&plan).await;
            for (rule, error) in &report.failures {
                tracing::warn!(%rule, message = %plan.message_id, %error, "kural eylemi başarısız");
            }
        }
    }

    /// Tek planın yan etkilerini yürütür.
    pub async fn execute(&self, plan: &ActionPlan) -> EffectReport {
        let mut report = EffectReport::default();
        let envelope = match self.storage.read().message_envelope(plan.message_id).await {
            Ok(Some(envelope)) => envelope,
            Ok(None) => return report,
            Err(e) => {
                report.failures.extend(plan.actions.iter().map(|a| (a.rule_id, e.to_string())));
                return report;
            }
        };
        for planned in &plan.actions {
            let result = match &planned.action {
                RuleAction::ForwardTo(targets) if !targets.is_empty() => {
                    let to: Vec<String> = targets.iter().map(|t| t.address.clone()).collect();
                    self.forward(&envelope, to, planned.rule_id).await.map(|()| report.forwarded += 1)
                }
                RuleAction::AutoReply { body } => match &planned.recipient {
                    Some(to) => self.auto_reply(&envelope, &to.address, body, planned.rule_id).await.map(|()| report.auto_replied += 1),
                    None => Ok(()),
                },
                RuleAction::Notify(text) => {
                    let title = envelope.from_name.clone().or_else(|| envelope.from_address.clone()).unwrap_or_default();
                    let body = text.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| envelope.subject.clone());
                    self.notifier.notify(Notification { message_id: envelope.id, title, body });
                    report.notified += 1;
                    Ok(())
                }
                RuleAction::CopyToFolder(Some(folder)) => self.copy(&envelope, *folder).await.map(|()| report.copied += 1),
                _ => Ok(()),
            };
            if let Err(e) = result {
                report.failures.push((planned.rule_id, e.to_string()));
            }
        }
        report
    }

    async fn sender(&self, envelope: &MessageEnvelope) -> DomainResult<(Sender, AccountKind)> {
        let account = self
            .storage
            .read()
            .account(envelope.account_id)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "account", id: envelope.account_id.to_string() })?;
        Ok((Sender { name: account.display_name, address: account.email_address }, account.kind))
    }

    fn raw_blob(envelope: &MessageEnvelope) -> DomainResult<rustlook_core::model::BlobHash> {
        envelope.raw_blob.ok_or_else(|| DomainError::Validation("iletinin gövdesi henüz indirilmedi".into()))
    }

    async fn forward(&self, envelope: &MessageEnvelope, to: Vec<String>, rule: RuleId) -> DomainResult<()> {
        let raw_hash = Self::raw_blob(envelope)?;
        let (sender, _) = self.sender(envelope).await?;
        let frame = compose::forward_frame(&sender, envelope, &to, rule, self.clock.now_ms())?;
        let original = self.storage.open_blob(raw_hash).await?;
        let raw: BoxedAsyncRead = Box::pin(std::io::Cursor::new(frame.prefix).chain(original).chain(std::io::Cursor::new(frame.suffix)));
        self.outbox.submit(Outgoing { account_id: envelope.account_id, raw, recipients: to, bcc: Vec::new() }).await?;
        Ok(())
    }

    async fn auto_reply(&self, envelope: &MessageEnvelope, to: &str, body: &str, rule: RuleId) -> DomainResult<()> {
        let (sender, _) = self.sender(envelope).await?;
        let raw = compose::auto_reply(&sender, envelope, to, body, rule, self.clock.now_ms())?;
        let raw: BoxedAsyncRead = Box::pin(std::io::Cursor::new(raw));
        self.outbox.submit(Outgoing { account_id: envelope.account_id, raw, recipients: vec![to.to_owned()], bcc: Vec::new() }).await?;
        Ok(())
    }

    /// Yerel kopya; IMAP hesabında sunucudaki klasöre `APPEND` de kuyruğa girer.
    async fn copy(&self, envelope: &MessageEnvelope, folder: FolderId) -> DomainResult<()> {
        let raw_hash = Self::raw_blob(envelope)?;
        let store: Arc<dyn MailSyncStore> = Arc::clone(&self.storage) as Arc<dyn MailSyncStore>;
        let raw = store.open_blob(raw_hash).await?;
        let meta = RemoteMeta { uid: 0, flags: MessageFlags::default(), modseq: None, received_at: envelope.sent_at, size: envelope.size_bytes };
        let mut message = ingest_full(&store, raw, meta, &self.limits, self.clock.now_ms()).await?;
        message.id = MessageId::new();
        message.remote_uid = None;
        message.remote_id = None;
        let size = message.size_bytes;
        let ids = self.storage.writer().ingest_messages(envelope.account_id, folder, vec![message]).await?;
        let (_, kind) = self.sender(envelope).await?;
        let remote = self.storage.read().folder_tree(envelope.account_id).await?.into_iter().any(|f| f.id == folder && f.is_remote);
        if let (AccountKind::ImapSmtp, true, Some(id)) = (kind, remote, ids.first()) {
            let append = AppendPayload { folder_id: folder, raw_blob: raw_hash, size_bytes: size, seen: false };
            self.storage
                .writer()
                .enqueue_command(NewCommand {
                    account_id: envelope.account_id,
                    op_kind: OpKind::Append,
                    target_kind: TargetKind::Message,
                    target_id: id.as_uuid(),
                    payload: serde_json::to_value(&append).map_err(|e| DomainError::Integrity(e.to_string()))?,
                    rollback: None,
                    idempotency_key: Some(format!("rule-copy:{id}")),
                    coalesce_key: None,
                    depends_on: None,
                    base_revision: None,
                })
                .await?;
        }
        Ok(())
    }
}
