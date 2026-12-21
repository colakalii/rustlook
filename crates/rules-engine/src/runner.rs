//! Kural çalıştırıcı: depodan kuralları ve bağlamı okur, planı üretir ve
//! uygulatır. Planlama saf kalır; G/Ç yalnız [`RuleStore`] portundadır.

use crate::compile::{RuleIssue, RuleSet};
use crate::facts::MailFacts;
use crate::model::{Direction, Rule};
use crate::planner::{ActionPlan, Evaluation, PlanContext, PriorApplication, ReplyGuard};
use rustlook_core::DomainResult;
use rustlook_core::ids::{AccountId, MessageId, RuleId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Kural motorunun depo portu (üretimde `storage-sync`).
#[async_trait::async_trait]
pub trait RuleStore: Send + Sync + 'static {
    /// Hesaba uygulanabilir kurallar (hesaba özel + tüm hesaplar), etkin/devre dışı hepsi.
    async fn rules(&self, account_id: AccountId, direction: Direction) -> DomainResult<Vec<Rule>>;

    /// Hesabın kendi adresleri (normalize).
    async fn own_addresses(&self, account_id: AccountId) -> DomainResult<Vec<String>>;

    /// E-postaya daha önce uygulanmış kurallar (`rule_applications`).
    async fn prior_applications(&self, message_id: MessageId) -> DomainResult<Vec<PriorApplication>>;

    /// Verilen kurallardan hangileri bu göndericiye (normalize) daha önce otomatik yanıt verdi.
    async fn replied_rules(&self, rule_ids: &[RuleId], sender: &str) -> DomainResult<Vec<RuleId>>;

    /// Planı tek işlemde uygular: yerel değişiklikler + sunucu komutları +
    /// `rule_applications` kayıtları. Aynı plan iki kez uygulanırsa ikincisi etkisizdir.
    async fn apply_plan(&self, plan: &ActionPlan) -> DomainResult<()>;
}

/// Çalıştırma sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// Plan uygulandı (boş olabilir).
    Applied(ActionPlan),
    /// Gövde gerekli: indirildikten sonra yeniden çağrılmalı.
    NeedsBody,
}

/// Kural kümesi önbellekli çalıştırıcı.
pub struct RuleRunner {
    store: Arc<dyn RuleStore>,
    cache: Mutex<HashMap<(AccountId, Direction), Arc<RuleSet>>>,
    on_issue: Box<dyn Fn(&RuleIssue) + Send + Sync>,
}

impl std::fmt::Debug for RuleRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuleRunner").finish_non_exhaustive()
    }
}

struct PrefetchedReplies(Vec<RuleId>);

impl ReplyGuard for PrefetchedReplies {
    fn already_replied(&self, rule_id: RuleId, _sender: &str) -> bool {
        self.0.contains(&rule_id)
    }
}

impl RuleRunner {
    /// Yeni çalıştırıcı; derleme sorunları `tracing` ile günlüğe yazılır.
    #[must_use]
    pub fn new(store: Arc<dyn RuleStore>) -> Self {
        Self::with_issue_handler(store, |issue| tracing::warn!(%issue, "kural sorunu"))
    }

    /// Derleme sorunlarını (UI'da gösterilmek üzere) özel işleyiciye ileten çalıştırıcı.
    #[must_use]
    pub fn with_issue_handler(store: Arc<dyn RuleStore>, handler: impl Fn(&RuleIssue) + Send + Sync + 'static) -> Self {
        Self { store, cache: Mutex::new(HashMap::new()), on_issue: Box::new(handler) }
    }

    /// Kurallar değişti: önbelleği boşalt (kural düzenleme ekranı çağırır).
    pub fn invalidate(&self) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.clear();
        }
    }

    async fn rule_set(&self, account_id: AccountId, direction: Direction) -> DomainResult<Arc<RuleSet>> {
        if let Some(set) = self.cache.lock().ok().and_then(|c| c.get(&(account_id, direction)).cloned()) {
            return Ok(set);
        }
        let rules = self.store.rules(account_id, direction).await?;
        let (set, issues) = RuleSet::compile(&rules);
        for issue in &issues {
            (self.on_issue)(issue);
        }
        let set = Arc::new(set);
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert((account_id, direction), Arc::clone(&set));
        }
        Ok(set)
    }

    /// Kuralların gövde isteyip istemediği (senkronizasyon gövdeyi önceden indirsin mi).
    ///
    /// # Errors
    /// Kurallar okunamazsa.
    pub async fn needs_body(&self, account_id: AccountId, direction: Direction) -> DomainResult<bool> {
        Ok(self.rule_set(account_id, direction).await?.needs_body(direction))
    }

    /// E-postayı kurallardan geçirir ve planı uygulatır.
    ///
    /// # Errors
    /// Depo okunamaz veya plan uygulanamazsa (plan uygulanmamış sayılır;
    /// idempotentlik sayesinde yeniden denemek güvenlidir).
    pub async fn process(&self, facts: &MailFacts, direction: Direction) -> DomainResult<RunOutcome> {
        let set = self.rule_set(facts.account_id, direction).await?;
        if set.is_empty() {
            return Ok(RunOutcome::Applied(ActionPlan {
                message_id: facts.message_id,
                actions: Vec::new(),
                skipped: Vec::new(),
                evaluated: Vec::new(),
                stopped_by: None,
            }));
        }
        let own = self.store.own_addresses(facts.account_id).await?;
        let prior = self.store.prior_applications(facts.message_id).await?;
        let replied = match facts.from.as_ref() {
            Some(sender) => {
                let ids: Vec<RuleId> = set.rules().iter().map(crate::compile::CompiledRule::id).collect();
                self.store.replied_rules(&ids, &sender.normalized()).await?
            }
            None => Vec::new(),
        };
        let evaluation = {
            let guard = PrefetchedReplies(replied);
            let ctx = PlanContext { direction, own_addresses: &own, prior: &prior, reply_guard: &guard };
            set.plan(facts, &ctx)
        };
        match evaluation {
            Evaluation::NeedsBody { .. } => Ok(RunOutcome::NeedsBody),
            Evaluation::Plan(plan) => {
                self.store.apply_plan(&plan).await?;
                Ok(RunOutcome::Applied(plan))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::BodyText;
    use crate::model::{Condition, ConditionField, Operator, RuleAction};
    use crate::planner::RuleOutcome;
    use rustlook_core::model::EmailAddress;

    #[derive(Default)]
    struct MemStore {
        rules: Mutex<Vec<Rule>>,
        applied: Mutex<Vec<ActionPlan>>,
        loads: Mutex<u32>,
    }

    #[async_trait::async_trait]
    impl RuleStore for MemStore {
        async fn rules(&self, _: AccountId, _: Direction) -> DomainResult<Vec<Rule>> {
            *self.loads.lock().unwrap() += 1;
            Ok(self.rules.lock().unwrap().clone())
        }
        async fn own_addresses(&self, _: AccountId) -> DomainResult<Vec<String>> {
            Ok(vec!["ben@ornek.com".into()])
        }
        async fn prior_applications(&self, message_id: MessageId) -> DomainResult<Vec<PriorApplication>> {
            Ok(self
                .applied
                .lock()
                .unwrap()
                .iter()
                .filter(|p| p.message_id == message_id)
                .flat_map(|p| &p.evaluated)
                .map(|a| PriorApplication {
                    rule_id: a.rule_id,
                    version: a.version,
                    matched: a.outcome == RuleOutcome::Matched,
                })
                .collect())
        }
        async fn replied_rules(&self, _: &[RuleId], _: &str) -> DomainResult<Vec<RuleId>> {
            Ok(Vec::new())
        }
        async fn apply_plan(&self, plan: &ActionPlan) -> DomainResult<()> {
            self.applied.lock().unwrap().push(plan.clone());
            Ok(())
        }
    }

    fn facts() -> MailFacts {
        let mut f = MailFacts::new(MessageId::new(), AccountId::new());
        f.from = Some(EmailAddress::new(None, "patron@firma.com"));
        f.subject = "Acil toplantı".into();
        f
    }

    #[tokio::test]
    async fn processes_caches_and_replays_idempotently() {
        let store = Arc::new(MemStore::default());
        store.rules.lock().unwrap().push(
            Rule::incoming("acil", 1)
                .when(Condition::new(ConditionField::Subject, Operator::Contains, "acil"))
                .then(RuleAction::Flag),
        );
        let runner = RuleRunner::new(store.clone());
        let f = facts();
        let RunOutcome::Applied(first) = runner.process(&f, Direction::Incoming).await.unwrap() else { panic!() };
        assert_eq!(first.actions.len(), 1);

        // Aynı e-posta tekrar işlenirse (ör. çökme sonrası) eylem tekrar üretilmez.
        let RunOutcome::Applied(second) = runner.process(&f, Direction::Incoming).await.unwrap() else { panic!() };
        assert!(second.actions.is_empty());
        assert_eq!(*store.loads.lock().unwrap(), 1, "kurallar önbellekten");

        runner.invalidate();
        assert!(!runner.needs_body(f.account_id, Direction::Incoming).await.unwrap());
        assert_eq!(*store.loads.lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn needs_body_is_reported_and_nothing_applied() {
        let store = Arc::new(MemStore::default());
        store.rules.lock().unwrap().push(
            Rule::incoming("gövde", 1)
                .when(Condition::new(ConditionField::Body, Operator::Contains, "gizli"))
                .then(RuleAction::Delete),
        );
        let issues = Arc::new(Mutex::new(0));
        let counter = Arc::clone(&issues);
        let runner = RuleRunner::with_issue_handler(store.clone(), move |_| *counter.lock().unwrap() += 1);
        let mut f = facts();
        assert_eq!(runner.process(&f, Direction::Incoming).await.unwrap(), RunOutcome::NeedsBody);
        assert!(store.applied.lock().unwrap().is_empty());
        f.body = BodyText::Available("gizli belge".into());
        let RunOutcome::Applied(plan) = runner.process(&f, Direction::Incoming).await.unwrap() else { panic!() };
        assert_eq!(plan.actions.len(), 1);
        assert_eq!(*issues.lock().unwrap(), 0);
    }
}
