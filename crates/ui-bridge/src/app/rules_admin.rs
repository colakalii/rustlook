//! Kural düzenleme ekranının veri biçimi ve kayıt işlemleri.

use rustlook_core::ids::{AccountId, FolderId, RuleId};
use rustlook_core::model::EmailAddress;
use rustlook_core::{DomainError, DomainResult};
use rules_engine::{Condition, ConditionField, Direction, MatchMode, Operator, Rule, RuleAction, RuleRunner, RuleStore};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::str::FromStr as _;
use std::sync::Arc;
use storage_sync::Storage;

/// Koşul (alan ve işleç veritabanı adlarıyla: `from`, `contains` ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionDto {
    /// Alan.
    pub field: String,
    /// İşleç.
    pub operator: String,
    /// Değer.
    #[serde(default)]
    pub value: Option<String>,
    /// Tersine çevir ("içermiyorsa").
    #[serde(default)]
    pub negate: bool,
}

/// Eylem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionDto {
    /// Klasöre taşı.
    MoveToFolder {
        /// Hedef.
        folder_id: FolderId,
    },
    /// Klasöre kopyala.
    CopyToFolder {
        /// Hedef.
        folder_id: FolderId,
    },
    /// Sil.
    Delete,
    /// Okundu işaretle.
    MarkRead,
    /// Bayrakla.
    Flag,
    /// İlet.
    ForwardTo {
        /// Adresler.
        addresses: Vec<String>,
    },
    /// Otomatik yanıt.
    AutoReply {
        /// Metin.
        body: String,
    },
    /// Bildirim.
    Notify {
        /// Metin.
        #[serde(default)]
        text: Option<String>,
    },
}

/// Düzenleme ekranındaki kural.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleDto {
    /// Kimlik (yeni kuralda yok).
    #[serde(default)]
    pub id: Option<RuleId>,
    /// Hesap (`None`: tüm hesaplar).
    #[serde(default)]
    pub account_id: Option<AccountId>,
    /// Ad.
    pub name: String,
    /// `true`: giden posta kuralı (gönderilen ileti Gönderilmiş Öğeler'e
    /// düşünce uygulanır); `false`: gelen posta kuralı.
    #[serde(default)]
    pub outgoing: bool,
    /// Etkin.
    pub enabled: bool,
    /// `true`: koşullardan herhangi biri yeter.
    #[serde(default)]
    pub match_any: bool,
    /// Bu kuraldan sonra başka kural işletme.
    #[serde(default)]
    pub stop_processing: bool,
    /// Sıra (küçük önce).
    #[serde(default)]
    pub priority: i64,
    /// Koşullar.
    pub conditions: Vec<ConditionDto>,
    /// Eylemler.
    pub actions: Vec<ActionDto>,
}

fn to_dto(rule: &Rule) -> RuleDto {
    RuleDto {
        id: Some(rule.id),
        account_id: rule.account_id,
        name: rule.name.clone(),
        outgoing: rule.direction == Direction::Outgoing,
        enabled: rule.enabled,
        match_any: rule.match_mode == MatchMode::Any,
        stop_processing: rule.stop_processing,
        priority: rule.priority,
        conditions: rule
            .conditions
            .iter()
            .map(|c| ConditionDto { field: c.field.as_str().into(), operator: c.operator.as_str().into(), value: c.value.clone(), negate: c.negate })
            .collect(),
        actions: rule
            .actions
            .iter()
            .filter_map(|a| match a {
                RuleAction::MoveToFolder(Some(f)) => Some(ActionDto::MoveToFolder { folder_id: *f }),
                RuleAction::CopyToFolder(Some(f)) => Some(ActionDto::CopyToFolder { folder_id: *f }),
                RuleAction::Delete => Some(ActionDto::Delete),
                RuleAction::MarkRead => Some(ActionDto::MarkRead),
                RuleAction::Flag => Some(ActionDto::Flag),
                RuleAction::ForwardTo(list) => Some(ActionDto::ForwardTo { addresses: list.iter().map(|a| a.address.clone()).collect() }),
                RuleAction::AutoReply { body } => Some(ActionDto::AutoReply { body: body.clone() }),
                RuleAction::Notify(text) => Some(ActionDto::Notify { text: text.clone() }),
                // Ekranda düzenlenmeyen eylemler (kategori, önem) listede gösterilmez.
                _ => None,
            })
            .collect(),
    }
}

/// DTO'yu kurala çevirir.
///
/// # Errors
/// Bilinmeyen alan/işleç, boş ad, koşulsuz veya eylemsiz kural.
pub fn from_dto(dto: RuleDto, version: i64) -> DomainResult<Rule> {
    if dto.name.trim().is_empty() {
        return Err(DomainError::Validation("kurala bir ad verin".into()));
    }
    if dto.actions.is_empty() {
        return Err(DomainError::Validation("en az bir eylem seçin".into()));
    }
    if dto.outgoing && dto.actions.iter().any(|a| matches!(a, ActionDto::AutoReply { .. })) {
        return Err(DomainError::Validation("giden posta kuralında otomatik yanıt olamaz".into()));
    }
    let conditions = dto
        .conditions
        .into_iter()
        .map(|c| {
            let field = ConditionField::from_str(&c.field).map_err(|_| DomainError::Validation(format!("bilinmeyen alan: {}", c.field)))?;
            let operator = Operator::from_str(&c.operator).map_err(|_| DomainError::Validation(format!("bilinmeyen işleç: {}", c.operator)))?;
            Ok(Condition { field, operator, header_name: None, value: c.value.filter(|v| !v.trim().is_empty()), negate: c.negate })
        })
        .collect::<DomainResult<Vec<_>>>()?;
    let actions = dto
        .actions
        .into_iter()
        .map(|a| match a {
            ActionDto::MoveToFolder { folder_id } => Ok(RuleAction::MoveToFolder(Some(folder_id))),
            ActionDto::CopyToFolder { folder_id } => Ok(RuleAction::CopyToFolder(Some(folder_id))),
            ActionDto::Delete => Ok(RuleAction::Delete),
            ActionDto::MarkRead => Ok(RuleAction::MarkRead),
            ActionDto::Flag => Ok(RuleAction::Flag),
            ActionDto::ForwardTo { addresses } => {
                let list = addresses
                    .iter()
                    .filter(|a| !a.trim().is_empty())
                    .map(|a| super::send::parse_recipient(a).map(|(name, address)| EmailAddress { name, address }))
                    .collect::<DomainResult<Vec<_>>>()?;
                if list.is_empty() {
                    return Err(DomainError::Validation("iletilecek adres girin".into()));
                }
                Ok(RuleAction::ForwardTo(list))
            }
            ActionDto::AutoReply { body } => Ok(RuleAction::AutoReply { body }),
            ActionDto::Notify { text } => Ok(RuleAction::Notify(text.filter(|t| !t.trim().is_empty()))),
        })
        .collect::<DomainResult<Vec<_>>>()?;
    Ok(Rule {
        id: dto.id.unwrap_or_default(),
        account_id: dto.account_id,
        name: dto.name.trim().to_owned(),
        direction: if dto.outgoing { Direction::Outgoing } else { Direction::Incoming },
        match_mode: if dto.match_any { MatchMode::Any } else { MatchMode::All },
        priority: dto.priority,
        enabled: dto.enabled,
        stop_processing: dto.stop_processing,
        version,
        conditions,
        actions,
    })
}

/// Kural yönetimi.
pub struct RuleAdmin {
    storage: Arc<Storage>,
    runner: Arc<RuleRunner>,
}

impl std::fmt::Debug for RuleAdmin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuleAdmin").finish_non_exhaustive()
    }
}

impl RuleAdmin {
    /// Yeni yönetici; kayıttan sonra `runner` önbelleği boşaltılır.
    #[must_use]
    pub fn new(storage: Arc<Storage>, runner: Arc<RuleRunner>) -> Self {
        Self { storage, runner }
    }

    /// Tüm gelen ve giden posta kuralları (genel + hesap başına), sırayla.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn list(&self) -> DomainResult<Vec<RuleDto>> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for account in self.storage.read().accounts().await? {
            for direction in [Direction::Incoming, Direction::Outgoing] {
                for rule in RuleStore::rules(&*self.storage, account.id, direction).await? {
                    if seen.insert(rule.id) {
                        out.push(to_dto(&rule));
                    }
                }
            }
        }
        out.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.name.cmp(&b.name)));
        Ok(out)
    }

    /// Kaydeder (yeni ya da güncelleme; sürüm artar).
    ///
    /// # Errors
    /// Geçersiz kural veya depolama hatası.
    pub async fn save(&self, dto: RuleDto) -> DomainResult<RuleId> {
        let existing = match dto.id {
            Some(id) => self.list().await?.into_iter().find(|r| r.id == Some(id)).map(|_| id),
            None => None,
        };
        let version = if existing.is_some() { chrono::Utc::now().timestamp_millis() } else { 1 };
        let rule = from_dto(dto, version)?;
        let id = rule.id;
        self.storage.writer().save_rule(rule).await?;
        self.runner.invalidate();
        Ok(id)
    }

    /// Siler.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn delete(&self, id: RuleId) -> DomainResult<bool> {
        let deleted = self.storage.writer().delete_rule(id).await?;
        self.runner.invalidate();
        Ok(deleted)
    }
}
