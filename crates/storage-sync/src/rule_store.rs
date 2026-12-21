//! Kural motorunun depo cephesi: [`rules_engine::RuleStore`] uygulaması,
//! e-postadan [`MailFacts`] kurma ve gelen postayı kurallardan geçiren dağıtıcı.

use crate::db::codec::{get, get_enum};
use crate::error::db_err;
use crate::storage::Storage;
use rustlook_core::ids::{AccountId, CategoryId, FolderId, MessageId, RuleId};
use rustlook_core::model::{BlobHash, EmailAddress};
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use rules_engine::{
    ActionPlan, BodyText, Condition, ConditionField, Direction, MailFacts, MatchMode, Operator, PriorApplication,
    Rule, RuleAction, RuleActionKind, RuleRunner, RuleStore, RunOutcome, parse_header_block,
};
use sqlx::Row;
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

/// Başlık okumak için ham iletiden okunacak en fazla bayt.
const MAX_HEADER_BYTES: u64 = 64 * 1024;

/// Hesap oluşturulmadan bu kadar önce alınmış postaya da kural uygulanır
/// (sunucu ile bilgisayar saati arasındaki küçük farklar için).
const RULE_GRACE_MS: i64 = 10 * 60 * 1000;

#[async_trait::async_trait]
impl RuleStore for Storage {
    async fn rules(&self, account_id: AccountId, direction: Direction) -> DomainResult<Vec<Rule>> {
        let pool = self.read().pool();
        let rows = sqlx::query(
            "SELECT id, account_id, name, direction, match_mode, priority, is_enabled, stop_processing, rule_version \
               FROM rules WHERE (account_id = ? OR account_id IS NULL) AND direction = ?",
        )
        .bind(account_id.as_uuid())
        .bind(direction.as_str())
        .fetch_all(pool)
        .await
        .map_err(db_err("kuralları okuma"))?;
        let mut rules = Vec::with_capacity(rows.len());
        for row in rows {
            let id: uuid::Uuid = get(&row, "id")?;
            let account: Option<uuid::Uuid> = get(&row, "account_id")?;
            let mut rule = Rule {
                id: RuleId::from_uuid(id),
                account_id: account.map(AccountId::from_uuid),
                name: get(&row, "name")?,
                direction: get::<String>(&row, "direction")?.parse()?,
                match_mode: get::<String>(&row, "match_mode")?.parse::<MatchMode>()?,
                priority: get(&row, "priority")?,
                enabled: get::<i64>(&row, "is_enabled")? != 0,
                stop_processing: get::<i64>(&row, "stop_processing")? != 0,
                version: get(&row, "rule_version")?,
                conditions: Vec::new(),
                actions: Vec::new(),
            };
            let conditions = sqlx::query(
                "SELECT field, operator, header_name, value, negate FROM rule_conditions WHERE rule_id = ? ORDER BY position",
            )
            .bind(id)
            .fetch_all(pool)
            .await
            .map_err(db_err("kural koşulları"))?;
            for c in conditions {
                rule.conditions.push(Condition {
                    field: get::<String>(&c, "field")?.parse::<ConditionField>()?,
                    operator: get::<String>(&c, "operator")?.parse::<Operator>()?,
                    header_name: get(&c, "header_name")?,
                    value: get(&c, "value")?,
                    negate: get::<i64>(&c, "negate")? != 0,
                });
            }
            let actions = sqlx::query(
                "SELECT action, target_folder_id, target_category_id, argument FROM rule_actions \
                  WHERE rule_id = ? ORDER BY position",
            )
            .bind(id)
            .fetch_all(pool)
            .await
            .map_err(db_err("kural eylemleri"))?;
            for a in actions {
                let kind: RuleActionKind = get::<String>(&a, "action")?.parse()?;
                let folder: Option<uuid::Uuid> = get(&a, "target_folder_id")?;
                let category: Option<uuid::Uuid> = get(&a, "target_category_id")?;
                let argument: Option<String> = get(&a, "argument")?;
                match RuleAction::from_row(
                    kind,
                    folder.map(FolderId::from_uuid),
                    category.map(CategoryId::from_uuid),
                    argument.as_deref(),
                ) {
                    Ok(action) => rule.actions.push(action),
                    // Bozuk argüman: eylem düşer, derleyici kalan kuralı değerlendirir.
                    Err(e) => tracing::warn!(rule = %rule.id, error = %e, "geçersiz kural eylemi atlandı"),
                }
            }
            rules.push(rule);
        }
        Ok(rules)
    }

    async fn own_addresses(&self, account_id: AccountId) -> DomainResult<Vec<String>> {
        let address: Option<String> = sqlx::query_scalar("SELECT email_address FROM accounts WHERE id = ?")
            .bind(account_id.as_uuid())
            .fetch_optional(self.read().pool())
            .await
            .map_err(db_err("hesap adresi"))?;
        Ok(address.map(|a| a.trim().to_lowercase()).into_iter().collect())
    }

    async fn prior_applications(&self, message_id: MessageId) -> DomainResult<Vec<PriorApplication>> {
        let rows = sqlx::query("SELECT rule_id, rule_version, outcome FROM rule_applications WHERE message_id = ?")
            .bind(message_id.as_uuid())
            .fetch_all(self.read().pool())
            .await
            .map_err(db_err("kural geçmişi"))?;
        rows.iter()
            .map(|row| {
                Ok(PriorApplication {
                    rule_id: RuleId::from_uuid(get(row, "rule_id")?),
                    version: get(row, "rule_version")?,
                    matched: get::<String>(row, "outcome")? == "matched",
                })
            })
            .collect()
    }

    async fn replied_rules(&self, rule_ids: &[RuleId], sender: &str) -> DomainResult<Vec<RuleId>> {
        let rows: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT rule_id FROM rule_auto_replies WHERE sender = ?")
            .bind(sender)
            .fetch_all(self.read().pool())
            .await
            .map_err(db_err("otomatik yanıt geçmişi"))?;
        Ok(rows.into_iter().map(RuleId::from_uuid).filter(|id| rule_ids.contains(id)).collect())
    }

    async fn apply_plan(&self, plan: &ActionPlan) -> DomainResult<()> {
        if plan.actions.is_empty() && plan.evaluated.iter().all(|a| a.replayed) {
            return Ok(());
        }
        self.writer().apply_rule_plan(plan.clone()).await
    }
}

impl Storage {
    /// Kural değerlendirmesi için e-posta olguları. Başlıklar ham iletinin ilk
    /// 64 KB'ından okunur; `with_body` ise düz metin gövde
    /// [`MailFacts::MAX_BODY_CHARS`] bayta kadar yüklenir.
    ///
    /// # Errors
    /// E-posta yoksa [`DomainError::NotFound`]; blob okunamazsa ilgili hata.
    pub async fn load_rule_facts(&self, message_id: MessageId, with_body: bool) -> DomainResult<MailFacts> {
        let pool = self.read().pool();
        let row = sqlx::query(
            "SELECT account_id, subject, from_name, from_address, size_bytes, has_attachments, importance, \
                    raw_blob_hash, body_text_blob_hash FROM messages WHERE id = ?",
        )
        .bind(message_id.as_uuid())
        .fetch_optional(pool)
        .await
        .map_err(db_err("kural olguları"))?
        .ok_or_else(|| DomainError::NotFound { entity: "message", id: message_id.to_string() })?;

        let mut facts = MailFacts::new(message_id, AccountId::from_uuid(get(&row, "account_id")?));
        facts.subject = get(&row, "subject")?;
        let from_address: Option<String> = get(&row, "from_address")?;
        let from_name: Option<String> = get(&row, "from_name")?;
        facts.from = from_address.map(|a| EmailAddress::new(from_name.as_deref(), &a));
        facts.size_bytes = u64::try_from(get::<i64>(&row, "size_bytes")?).unwrap_or(0);
        facts.has_attachments = get::<i64>(&row, "has_attachments")? != 0;
        facts.importance = get_enum(&row, "importance")?;

        let recipients = sqlx::query(
            "SELECT kind, display_name, address FROM message_recipients WHERE message_id = ? ORDER BY kind, position",
        )
        .bind(message_id.as_uuid())
        .fetch_all(pool)
        .await
        .map_err(db_err("alıcılar"))?;
        for r in recipients {
            let name: Option<String> = r.try_get("display_name").map_err(db_err("display_name"))?;
            let address = EmailAddress::new(name.as_deref(), &get::<String>(&r, "address")?);
            match get::<String>(&r, "kind")?.as_str() {
                "to" => facts.to.push(address),
                "cc" => facts.cc.push(address),
                "bcc" => facts.bcc.push(address),
                _ => {}
            }
        }

        let raw: Option<Vec<u8>> = get(&row, "raw_blob_hash")?;
        if let Some(hash) = raw {
            let bytes = self.read_blob_prefix(BlobHash::from_slice(&hash)?, MAX_HEADER_BYTES).await?;
            facts.headers = parse_header_block(&bytes);
        }
        let body: Option<Vec<u8>> = get(&row, "body_text_blob_hash")?;
        facts.body = match (with_body, body) {
            (true, Some(hash)) => {
                let limit = u64::try_from(MailFacts::MAX_BODY_CHARS).unwrap_or(u64::MAX);
                let bytes = self.read_blob_prefix(BlobHash::from_slice(&hash)?, limit).await?;
                BodyText::Available(String::from_utf8_lossy(&bytes).into_owned())
            }
            _ => BodyText::NotLoaded,
        };
        Ok(facts)
    }

    async fn read_blob_prefix(&self, hash: BlobHash, limit: u64) -> DomainResult<Vec<u8>> {
        let reader = self.blobs().open_reader(&hash).await?;
        let mut buf = Vec::new();
        reader
            .take(limit)
            .read_to_end(&mut buf)
            .await
            .map_err(|e| DomainError::Io { context: "blob okuma", kind: e.kind(), message: e.to_string() })?;
        Ok(buf)
    }
}

/// Dağıtıcı özeti.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DispatchReport {
    /// Planı uygulanan e-posta.
    pub processed: u64,
    /// Gelen Kutusu dışında olduğu için atlanan.
    pub skipped: u64,
    /// Gövde indirilmediği için bekleyen.
    pub needs_body: u64,
}

/// Gelen postayı kurallardan geçirir: `MessagesIngested` olaylarını dinler,
/// Gelen Kutusu'na düşen her e-posta için [`RuleRunner::process`] çağırır.
///
/// Uygulama katmanının yürüteceği eylemleri (iletme, otomatik yanıt, bildirim,
/// kopyalama) içeren planlar `side_effects` kanalına gönderilir.
pub struct RuleDispatcher {
    storage: Arc<Storage>,
    runner: Arc<RuleRunner>,
    side_effects: Option<mpsc::Sender<ActionPlan>>,
}

impl std::fmt::Debug for RuleDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuleDispatcher").finish_non_exhaustive()
    }
}

impl RuleDispatcher {
    /// Yeni dağıtıcı.
    #[must_use]
    pub fn new(storage: Arc<Storage>, runner: Arc<RuleRunner>, side_effects: Option<mpsc::Sender<ActionPlan>>) -> Self {
        Self { storage, runner, side_effects }
    }

    /// Verilen e-postaları kurallardan geçirir: Gelen Kutusu'na düşenler
    /// gelen-posta, Gönderilmiş Öğeler'e düşenler giden-posta kurallarından.
    ///
    /// # Errors
    /// Depo hatası (o ana kadar işlenenler kalıcıdır; yeniden çağırmak güvenlidir).
    pub async fn process_incoming(&self, message_ids: &[MessageId]) -> DomainResult<DispatchReport> {
        let mut report = DispatchReport::default();
        for &id in message_ids {
            let row = sqlx::query(
                "SELECT f.role, m.account_id, m.received_at, a.created_at AS account_created_at \
                   FROM messages m JOIN folders f ON f.id = m.folder_id JOIN accounts a ON a.id = m.account_id \
                  WHERE m.id = ?",
            )
            .bind(id.as_uuid())
            .fetch_optional(self.storage.read().pool())
            .await
            .map_err(db_err("kural klasör rolü"))?;
            let Some(row) = row else {
                report.skipped += 1;
                continue;
            };
            let role: Option<String> = get(&row, "role")?;
            let direction = match role.as_deref() {
                Some("inbox") => Direction::Incoming,
                Some("sent") => Direction::Outgoing,
                _ => {
                    report.skipped += 1;
                    continue;
                }
            };
            // Kurallar yalnızca hesap kurulduktan SONRA gelen/gönderilen postaya
            // uygulanır (Outlook gibi). İlk eşitleme ve geçmişi indirme sırasında
            // sunucudaki eski iletiler de "yeni" görünür; kural onları taşırsa veya
            // silerse IMAP'te sunucudaki posta kutusu topluca değişir (Gmail'de
            // binlerce iletinin Gelen Kutusu'ndan/Çöp'e gitmesi).
            let received_at: i64 = get(&row, "received_at")?;
            let account_created_at: i64 = get(&row, "account_created_at")?;
            if received_at < account_created_at.saturating_sub(RULE_GRACE_MS) {
                report.skipped += 1;
                continue;
            }
            let account: uuid::Uuid = get(&row, "account_id")?;
            let with_body = self.runner.needs_body(AccountId::from_uuid(account), direction).await?;
            let facts = self.storage.load_rule_facts(id, with_body).await?;
            match self.runner.process(&facts, direction).await? {
                RunOutcome::NeedsBody => report.needs_body += 1,
                RunOutcome::Applied(plan) => {
                    report.processed += 1;
                    let external = plan.actions.iter().any(|a| {
                        matches!(
                            a.action,
                            RuleAction::ForwardTo(_) | RuleAction::AutoReply { .. } | RuleAction::Notify(_) | RuleAction::CopyToFolder(_)
                        )
                    });
                    if let (true, Some(tx)) = (external, &self.side_effects)
                        && tx.send(plan).await.is_err()
                    {
                        tracing::warn!("kural yan etki kanalı kapalı");
                    }
                }
            }
        }
        Ok(report)
    }

    /// İptal edilene kadar olayları dinler.
    pub async fn run(self, mut events: broadcast::Receiver<SystemEvent>, cancel: CancellationToken) {
        loop {
            let event = tokio::select! {
                () = cancel.cancelled() => return,
                event = events.recv() => event,
            };
            match event {
                Ok(SystemEvent::MessagesIngested { message_ids, .. }) => {
                    if let Err(e) = self.process_incoming(&message_ids).await {
                        tracing::warn!(error = %e, "posta kuralları uygulanamadı");
                    }
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(missed = n, "kural dağıtıcısı olay kaçırdı");
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }
}
