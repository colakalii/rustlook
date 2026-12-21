//! Eylem planı üretimi: sıralama, çatışma çözümü, döngü korumaları, idempotentlik.
//!
//! ## Çatışma kuralları (ilk karar kazanır)
//!
//! - **Konum**: ilk `move_to_folder` veya `delete` e-postanın son yerini belirler;
//!   sonraki taşıma/silme eylemleri [`SkipReason::LocationDecided`] ile atlanır.
//! - **Tek değerli** eylemler (`mark_read`, `flag`, `set_importance`, `notify`):
//!   ilki uygulanır, tekrarlar [`SkipReason::Duplicate`].
//! - **Çok değerli** eylemler (`copy_to_folder`, `set_category`, `forward_to`):
//!   hedef başına bir kez.
//! - `stop_processing` işaretli bir kural eşleşirse sonraki kurallar değerlendirilmez.
//!
//! ## Döngü korumaları
//!
//! Otomatik yanıt RFC 3834'e uyar: `Auto-Submitted`, `Precedence: bulk|list|junk`,
//! `List-Id`, `X-Auto-Response-Suppress`, sistem göndericileri (`mailer-daemon`,
//! `no-reply` ...) ve kendi adreslerimiz yanıtlanmaz; aynı kural aynı göndericiye
//! [`ReplyGuard`] izin vermedikçe ikinci kez yanıt vermez. Kuralın ürettiği
//! iletiler [`RULE_MARKER_HEADER`] taşır; bu başlığı taşıyan e-posta yeniden
//! iletilmez ve yanıtlanmaz.
//!
//! ## İdempotentlik
//!
//! Aynı `(kural, sürüm)` daha önce bu e-postaya uygulandıysa ([`PriorApplication`])
//! kural yeniden değerlendirilmez: önceki sonuç kullanılır ve eşleşmişse eylemleri
//! [`SkipReason::AlreadyApplied`] olarak işaretlenir (yine de konum ve
//! `stop_processing` kararlarına katılır). Böylece çökme sonrası yeniden işleme
//! veya senkronizasyon tekrarı aynı planı üretir ve hiçbir eylem iki kez yapılmaz.

use crate::compile::{CompiledRule, RuleSet};
use crate::facts::MailFacts;
use crate::matcher::{Truth, evaluate_all};
use crate::model::{Direction, RuleAction, RuleActionKind};
use rustlook_core::ids::{MessageId, RuleId};
use rustlook_core::model::EmailAddress;

/// Kuralın ürettiği iletilere (iletme, otomatik yanıt) eklenmesi gereken başlık.
pub const RULE_MARKER_HEADER: &str = "X-OutlookRS-Rule";

/// Otomatik yanıt geçmişi (üretimde `rule_applications` + gönderim kuyruğu).
pub trait ReplyGuard: Sync {
    /// Bu kural bu göndericiye (normalize adres) daha önce yanıt verdi mi?
    fn already_replied(&self, rule_id: RuleId, sender: &str) -> bool;
}

/// Geçmişi olmayan koruma (her göndericiye bir kez: yalnız plan içi tekrarı engeller).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoReplyHistory;

impl ReplyGuard for NoReplyHistory {
    fn already_replied(&self, _rule_id: RuleId, _sender: &str) -> bool {
        false
    }
}

/// Bu e-postaya daha önce uygulanmış kural kaydı (`rule_applications`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PriorApplication {
    /// Kural.
    pub rule_id: RuleId,
    /// Kuralın o zamanki sürümü.
    pub version: i64,
    /// Eşleşmiş miydi.
    pub matched: bool,
}

/// Değerlendirme bağlamı.
pub struct PlanContext<'a> {
    /// Akış.
    pub direction: Direction,
    /// Hesabın kendi adresleri (normalize, küçük harf).
    pub own_addresses: &'a [String],
    /// Önceki uygulamalar.
    pub prior: &'a [PriorApplication],
    /// Otomatik yanıt geçmişi.
    pub reply_guard: &'a dyn ReplyGuard,
}

impl std::fmt::Debug for PlanContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlanContext")
            .field("direction", &self.direction)
            .field("own_addresses", &self.own_addresses)
            .field("prior", &self.prior)
            .finish_non_exhaustive()
    }
}

/// Kural sonucu (`rule_applications.outcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleOutcome {
    /// Eşleşti.
    Matched,
    /// Eşleşmedi.
    NotMatched,
}

impl RuleOutcome {
    /// Veritabanı gösterimi.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::NotMatched => "not_matched",
        }
    }
}

/// Değerlendirilmiş kural.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliedRule {
    /// Kural.
    pub rule_id: RuleId,
    /// Sürüm.
    pub version: i64,
    /// Sonuç.
    pub outcome: RuleOutcome,
    /// Sonuç önceki kayıttan mı geldi (`true` ise yeniden yazılmaz).
    pub replayed: bool,
}

/// Uygulanacak eylem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedAction {
    /// Eylemi üreten kural.
    pub rule_id: RuleId,
    /// Eylem. `ForwardTo` yalnızca bu plan için yeni adresleri içerir.
    pub action: RuleAction,
    /// `AutoReply` için yanıtın gideceği adres.
    pub recipient: Option<EmailAddress>,
}

/// Neden atlandı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// Bu `(kural, sürüm)` daha önce uygulandı.
    AlreadyApplied,
    /// Konum (taşıma/silme) daha önceki bir kuralla belirlendi.
    LocationDecided,
    /// Aynı eylem/hedef zaten planda.
    Duplicate,
    /// Otomatik üretilmiş veya kural kaynaklı e-posta (döngü koruması).
    LoopGuard,
    /// Hedef kendi adresimiz.
    SelfAddressed,
    /// Bu kural bu göndericiye zaten yanıt verdi.
    AlreadyReplied,
    /// Yanıtlanacak gönderen yok.
    NoSender,
}

/// Atlanan eylem (UI'da "kural X şu eylemi atladı" açıklaması için).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedAction {
    /// Kural.
    pub rule_id: RuleId,
    /// Eylem türü.
    pub action: RuleActionKind,
    /// Neden.
    pub reason: SkipReason,
}

/// Eylem planı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionPlan {
    /// E-posta.
    pub message_id: MessageId,
    /// Uygulanacak eylemler (kural sırasıyla).
    pub actions: Vec<PlannedAction>,
    /// Atlanan eylemler.
    pub skipped: Vec<SkippedAction>,
    /// Değerlendirilen kurallar (`rule_applications` için).
    pub evaluated: Vec<AppliedRule>,
    /// İşlemeyi durduran kural.
    pub stopped_by: Option<RuleId>,
}

impl ActionPlan {
    /// Yapılacak bir şey yok mu.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.actions.is_empty()
    }
}

/// Değerlendirme sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Evaluation {
    /// Plan hazır.
    Plan(ActionPlan),
    /// Bir kuralın kararı gövdeye bağlı: gövde indirilip yeniden değerlendirilmeli.
    /// Hiçbir eylem uygulanmamalıdır (kısmi plan determinizmi bozar).
    NeedsBody {
        /// Gövde isteyen ilk kural.
        rule_id: RuleId,
    },
}

impl RuleSet {
    /// E-posta için eylem planı üretir. Saf fonksiyondur.
    #[must_use]
    pub fn plan(&self, facts: &MailFacts, ctx: &PlanContext<'_>) -> Evaluation {
        let mut state = PlanState::new(facts, ctx);
        for rule in &self.rules {
            if rule.direction != ctx.direction || rule.account_id.is_some_and(|a| a != facts.account_id) {
                continue;
            }
            let prior = ctx.prior.iter().find(|p| p.rule_id == rule.id && p.version == rule.version);
            let (matched, replayed) = match prior {
                Some(prior) => (prior.matched, true),
                None => match evaluate_all(rule.match_mode, &rule.conditions, facts) {
                    Truth::True => (true, false),
                    Truth::False => (false, false),
                    Truth::NeedsBody => return Evaluation::NeedsBody { rule_id: rule.id },
                },
            };
            state.plan.evaluated.push(AppliedRule {
                rule_id: rule.id,
                version: rule.version,
                outcome: if matched { RuleOutcome::Matched } else { RuleOutcome::NotMatched },
                replayed,
            });
            if !matched {
                continue;
            }
            for action in &rule.actions {
                state.add(rule, action, replayed);
            }
            if rule.stop_processing {
                state.plan.stopped_by = Some(rule.id);
                break;
            }
        }
        Evaluation::Plan(state.plan)
    }
}

/// Plan oluşturulurken tutulan karar durumu.
struct PlanState<'a> {
    facts: &'a MailFacts,
    ctx: &'a PlanContext<'a>,
    plan: ActionPlan,
    location_decided: bool,
    move_target: Option<rustlook_core::ids::FolderId>,
    singles: Vec<RuleActionKind>,
    copies: Vec<rustlook_core::ids::FolderId>,
    categories: Vec<rustlook_core::ids::CategoryId>,
    forwarded: Vec<String>,
    replied: Vec<RuleId>,
}

impl<'a> PlanState<'a> {
    fn new(facts: &'a MailFacts, ctx: &'a PlanContext<'a>) -> Self {
        Self {
            facts,
            ctx,
            plan: ActionPlan {
                message_id: facts.message_id,
                actions: Vec::new(),
                skipped: Vec::new(),
                evaluated: Vec::new(),
                stopped_by: None,
            },
            location_decided: false,
            move_target: None,
            singles: Vec::new(),
            copies: Vec::new(),
            categories: Vec::new(),
            forwarded: Vec::new(),
            replied: Vec::new(),
        }
    }

    fn skip(&mut self, rule: &CompiledRule, action: &RuleAction, reason: SkipReason) {
        self.plan.skipped.push(SkippedAction { rule_id: rule.id, action: action.kind(), reason });
    }

    fn push(&mut self, rule: &CompiledRule, action: RuleAction, recipient: Option<EmailAddress>) {
        self.plan.actions.push(PlannedAction { rule_id: rule.id, action, recipient });
    }

    /// Eylemi karar durumuna işler; `replayed` ise yalnız durumu günceller.
    fn add(&mut self, rule: &CompiledRule, action: &RuleAction, replayed: bool) {
        let verdict = self.decide(rule, action);
        match (verdict, replayed) {
            (Err(reason), _) => self.skip(rule, action, reason),
            (Ok(_), true) => self.skip(rule, action, SkipReason::AlreadyApplied),
            (Ok((action, recipient)), false) => self.push(rule, action, recipient),
        }
    }

    /// Kabul edilirse (gerekirse daraltılmış) eylemi döndürür ve durumu günceller.
    fn decide(
        &mut self,
        rule: &CompiledRule,
        action: &RuleAction,
    ) -> Result<(RuleAction, Option<EmailAddress>), SkipReason> {
        match action {
            RuleAction::MoveToFolder(_) | RuleAction::Delete => {
                if self.location_decided {
                    return Err(SkipReason::LocationDecided);
                }
                self.location_decided = true;
                if let RuleAction::MoveToFolder(target) = action {
                    self.move_target = *target;
                }
                Ok((action.clone(), None))
            }
            RuleAction::CopyToFolder(Some(folder)) => {
                if self.copies.contains(folder) || self.move_target == Some(*folder) {
                    return Err(SkipReason::Duplicate);
                }
                self.copies.push(*folder);
                Ok((action.clone(), None))
            }
            RuleAction::SetCategory(Some(category)) => {
                if self.categories.contains(category) {
                    return Err(SkipReason::Duplicate);
                }
                self.categories.push(*category);
                Ok((action.clone(), None))
            }
            RuleAction::MarkRead | RuleAction::Flag | RuleAction::SetImportance(_) | RuleAction::Notify(_) => {
                if self.singles.contains(&action.kind()) {
                    return Err(SkipReason::Duplicate);
                }
                self.singles.push(action.kind());
                Ok((action.clone(), None))
            }
            RuleAction::ForwardTo(list) => self.decide_forward(list),
            RuleAction::AutoReply { .. } => self.decide_reply(rule, action),
            // Derleyici hedefsiz eylemleri zaten eler; burada savunma amaçlı.
            RuleAction::CopyToFolder(None) | RuleAction::SetCategory(None) => Err(SkipReason::Duplicate),
        }
    }

    fn decide_forward(&mut self, list: &[EmailAddress]) -> Result<(RuleAction, Option<EmailAddress>), SkipReason> {
        if self.facts.header_values(RULE_MARKER_HEADER).next().is_some() {
            return Err(SkipReason::LoopGuard);
        }
        let mut fresh = Vec::new();
        let mut saw_self = false;
        for address in list {
            let normalized = address.normalized();
            if self.ctx.own_addresses.contains(&normalized) {
                saw_self = true;
            } else if !self.forwarded.contains(&normalized) {
                self.forwarded.push(normalized);
                fresh.push(address.clone());
            }
        }
        match (fresh.is_empty(), saw_self) {
            (false, _) => Ok((RuleAction::ForwardTo(fresh), None)),
            (true, true) => Err(SkipReason::SelfAddressed),
            (true, false) => Err(SkipReason::Duplicate),
        }
    }

    fn decide_reply(
        &mut self,
        rule: &CompiledRule,
        action: &RuleAction,
    ) -> Result<(RuleAction, Option<EmailAddress>), SkipReason> {
        let sender = self.facts.header_values("Reply-To").next().map_or_else(
            || self.facts.from.clone(),
            |reply_to| Some(EmailAddress::new(None, extract_address(reply_to))),
        );
        let Some(sender) = sender.filter(|s| !s.address.trim().is_empty()) else {
            return Err(SkipReason::NoSender);
        };
        let normalized = sender.normalized();
        if is_auto_generated(self.facts) || is_system_sender(&normalized) {
            return Err(SkipReason::LoopGuard);
        }
        if self.ctx.own_addresses.contains(&normalized) {
            return Err(SkipReason::SelfAddressed);
        }
        if self.replied.contains(&rule.id) || self.ctx.reply_guard.already_replied(rule.id, &normalized) {
            return Err(SkipReason::AlreadyReplied);
        }
        self.replied.push(rule.id);
        Ok((action.clone(), Some(sender)))
    }
}

/// `"Ad <a@b>"` → `"a@b"`.
fn extract_address(value: &str) -> &str {
    match (value.rfind('<'), value.rfind('>')) {
        (Some(start), Some(end)) if start < end => value.get(start + 1..end).unwrap_or(value).trim(),
        _ => value.trim(),
    }
}

/// RFC 3834 ve yaygın sağlayıcı başlıklarına göre otomatik üretilmiş mi.
fn is_auto_generated(facts: &MailFacts) -> bool {
    let has = |name: &str| facts.header_values(name).next().is_some();
    let any_value = |name: &str, pred: &dyn Fn(&str) -> bool| facts.header_values(name).any(|v| pred(&v.trim().to_ascii_lowercase()));
    any_value("Auto-Submitted", &|v| v != "no")
        || any_value("Precedence", &|v| matches!(v, "bulk" | "list" | "junk"))
        || any_value("X-Auto-Response-Suppress", &|v| {
            v.split(',').map(str::trim).any(|t| matches!(t, "all" | "oof" | "autoreply"))
        })
        || has("List-Id")
        || has(RULE_MARKER_HEADER)
}

fn is_system_sender(address: &str) -> bool {
    let local = address.split('@').next().unwrap_or_default();
    matches!(local, "mailer-daemon" | "postmaster" | "noreply" | "no-reply" | "donotreply" | "do-not-reply")
        || local.starts_with("bounce")
        || local.starts_with("owner-")
        || local.ends_with("-request")
}

#[cfg(test)]
mod tests;
