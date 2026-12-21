//! # rules-engine
//!
//! Saf ve deterministik kural değerlendirme: girdi bir e-postanın olguları
//! ([`MailFacts`]) ve kural listesi, çıktı bir eylem planıdır ([`ActionPlan`]).
//! Eylemleri uygulamak (taşıma, kuyruğa ekleme, `rule_applications` kaydı)
//! yazıcı aktörün işidir; bu crate G/Ç yapmaz.
//!
//! - [`model`]: kural, koşul ve eylem tipleri (veritabanı `CHECK` değerleriyle birebir).
//! - [`facts`]: değerlendirilen e-postanın görünümü.
//! - [`compile`]: doğrulama ve derleme ([`RuleSet`]); bozuk kural atlanır ve raporlanır.
//! - [`matcher`]: üç değerli (doğru / yanlış / gövde gerekli) koşul değerlendirme.
//! - [`planner`]: sıralama, çatışma çözümü, döngü korumaları ve idempotentlik.
//! - [`runner`]: önbellekli çalıştırıcı ve depo portu ([`RuleStore`]).
//!
//! ## Determinizm
//!
//! Aynı kurallar (hangi sırada verilirse verilsin), aynı olgular ve aynı bağlam
//! her zaman aynı planı üretir: kurallar `(öncelik, kimlik)` ile sıralanır,
//! eylemler kural sırasıyla toplanır, çatışmalarda **ilk karar kazanır**.

pub mod compile;
pub mod facts;
pub mod matcher;
pub mod model;
pub mod planner;
pub mod runner;
mod text;

pub use compile::{CompiledRule, RuleIssue, RuleSet};
pub use facts::{BodyText, MailFacts, parse_header_block};
pub use matcher::Truth;
pub use model::{
    Condition, ConditionField, Direction, MatchMode, Operator, Rule, RuleAction, RuleActionKind,
};
pub use planner::{
    ActionPlan, AppliedRule, Evaluation, NoReplyHistory, PlanContext, PlannedAction, PriorApplication, RULE_MARKER_HEADER, ReplyGuard,
    RuleOutcome, SkipReason, SkippedAction,
};
pub use runner::{RuleRunner, RuleStore, RunOutcome};
