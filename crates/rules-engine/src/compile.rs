//! Kuralların doğrulanması ve derlenmesi.
//!
//! Bozuk bir koşul kuralı **tamamen** devre dışı bırakır (koşulu yok saymak
//! eşleşmeyi genişletir, ör. yanlış e-postaları silebilir). Bozuk bir eylem ise
//! yalnızca o eylemi düşürür. Her iki durum da [`RuleIssue`] olarak raporlanır.

use crate::model::{Condition, ConditionField, Direction, MatchMode, Operator, Rule, RuleAction};
use crate::text::{fold, parse_size};
use rustlook_core::ids::{AccountId, RuleId};
use rustlook_core::model::Importance;
use regex::{Regex, RegexBuilder};
use std::fmt;

/// Kullanıcı düzenli ifadesinin derlenmiş program boyutu üst sınırı.
const REGEX_SIZE_LIMIT: usize = 256 * 1024;
/// Düzenli ifade kaynak uzunluğu üst sınırı.
const REGEX_SOURCE_LIMIT: usize = 1024;

/// Derlenmiş karşılaştırıcı.
#[derive(Debug, Clone)]
pub(crate) enum Matcher {
    Contains(String),
    Equals(String),
    StartsWith(String),
    EndsWith(String),
    Regex(Regex),
    GreaterThan(u64),
    LessThan(u64),
    Bool(bool),
    Exists,
}

/// Derlenmiş koşul.
#[derive(Debug, Clone)]
pub(crate) struct CompiledCondition {
    pub(crate) field: ConditionField,
    pub(crate) header_name: Option<String>,
    pub(crate) negate: bool,
    pub(crate) matcher: Matcher,
}

/// Doğrulanmış, çalıştırılmaya hazır kural.
#[derive(Debug, Clone)]
pub struct CompiledRule {
    pub(crate) id: RuleId,
    pub(crate) name: String,
    pub(crate) account_id: Option<AccountId>,
    pub(crate) direction: Direction,
    pub(crate) match_mode: MatchMode,
    pub(crate) priority: i64,
    pub(crate) stop_processing: bool,
    pub(crate) version: i64,
    pub(crate) conditions: Vec<CompiledCondition>,
    pub(crate) actions: Vec<RuleAction>,
}

impl CompiledRule {
    /// Kural kimliği.
    #[must_use]
    pub const fn id(&self) -> RuleId {
        self.id
    }

    /// Kural adı.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Kural sürümü.
    #[must_use]
    pub const fn version(&self) -> i64 {
        self.version
    }

    /// Geçerli eylemler.
    #[must_use]
    pub fn actions(&self) -> &[RuleAction] {
        &self.actions
    }
}

/// Derleme sırasında bulunan sorun.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleIssue {
    /// Kural.
    pub rule_id: RuleId,
    /// Kural adı (UI mesajı için).
    pub rule_name: String,
    /// Kural tamamen devre dışı mı (yoksa yalnız bir eylem mi düştü).
    pub rule_disabled: bool,
    /// Koşul veya eylemin sırası.
    pub position: usize,
    /// Açıklama.
    pub message: String,
}

impl fmt::Display for RuleIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let effect = if self.rule_disabled { "kural devre dışı" } else { "eylem atlandı" };
        write!(f, "'{}' #{}: {} ({effect})", self.rule_name, self.position, self.message)
    }
}

/// Derlenmiş, deterministik sıralı kural kümesi.
#[derive(Debug, Clone, Default)]
pub struct RuleSet {
    pub(crate) rules: Vec<CompiledRule>,
}

impl RuleSet {
    /// Kuralları doğrular, derler ve `(öncelik, kimlik)` sırasına dizer.
    /// Devre dışı kurallar atlanır (sorun sayılmaz).
    #[must_use]
    pub fn compile(rules: &[Rule]) -> (Self, Vec<RuleIssue>) {
        let mut compiled = Vec::with_capacity(rules.len());
        let mut issues = Vec::new();
        for rule in rules.iter().filter(|r| r.enabled) {
            if let Some(rule) = compile_rule(rule, &mut issues) {
                compiled.push(rule);
            }
        }
        compiled.sort_by_key(|r| (r.priority, r.id));
        (Self { rules: compiled }, issues)
    }

    /// Derlenmiş kurallar (çalışma sırasıyla).
    #[must_use]
    pub fn rules(&self) -> &[CompiledRule] {
        &self.rules
    }

    /// Kural yok mu.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Bu akış için herhangi bir kural `body` koşulu içeriyor mu? Senkronizasyon
    /// motoru buna bakarak gövdeyi önceden indirip indirmeyeceğine karar verir.
    #[must_use]
    pub fn needs_body(&self, direction: Direction) -> bool {
        self.rules
            .iter()
            .filter(|r| r.direction == direction)
            .flat_map(|r| &r.conditions)
            .any(|c| c.field == ConditionField::Body)
    }
}

fn compile_rule(rule: &Rule, issues: &mut Vec<RuleIssue>) -> Option<CompiledRule> {
    let issue = |position: usize, disabled: bool, message: String| RuleIssue {
        rule_id: rule.id,
        rule_name: rule.name.clone(),
        rule_disabled: disabled,
        position,
        message,
    };

    let mut conditions = Vec::with_capacity(rule.conditions.len());
    for (position, condition) in rule.conditions.iter().enumerate() {
        match compile_condition(condition) {
            Ok(compiled) => conditions.push(compiled),
            Err(message) => {
                issues.push(issue(position, true, message));
                return None;
            }
        }
    }

    let mut actions = Vec::with_capacity(rule.actions.len());
    for (position, action) in rule.actions.iter().enumerate() {
        match validate_action(action, rule.direction) {
            Ok(()) => actions.push(action.clone()),
            Err(message) => issues.push(issue(position, false, message)),
        }
    }
    if actions.is_empty() && !rule.stop_processing {
        issues.push(issue(0, true, "geçerli eylem yok".into()));
        return None;
    }

    Some(CompiledRule {
        id: rule.id,
        name: rule.name.clone(),
        account_id: rule.account_id,
        direction: rule.direction,
        match_mode: rule.match_mode,
        priority: rule.priority,
        stop_processing: rule.stop_processing,
        version: rule.version,
        conditions,
        actions,
    })
}

fn compile_condition(condition: &Condition) -> Result<CompiledCondition, String> {
    use ConditionField as F;
    use Operator as O;

    let header_name = match condition.field {
        F::Header => {
            let name = condition.header_name.as_deref().map(str::trim).unwrap_or_default();
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_graphic() && b != b':') {
                return Err("geçersiz başlık adı".into());
            }
            Some(name.to_owned())
        }
        _ => None,
    };

    let value = condition.value.as_deref();
    let required = || -> Result<&str, String> {
        value.filter(|v| !v.trim().is_empty()).ok_or_else(|| "değer eksik".to_owned())
    };

    let matcher = match (condition.field, condition.operator) {
        (_, O::Exists) => Matcher::Exists,
        (F::Size, O::GreaterThan) => Matcher::GreaterThan(parse_size(required()?).ok_or("geçersiz boyut")?),
        (F::Size, O::LessThan) => Matcher::LessThan(parse_size(required()?).ok_or("geçersiz boyut")?),
        (F::HasAttachment, O::Equals) => Matcher::Bool(match fold(required()?.trim()).as_str() {
            "true" | "1" | "evet" => true,
            "false" | "0" | "hayir" | "hayır" => false,
            _ => return Err("has_attachment: true/false bekleniyor".into()),
        }),
        (F::Importance, O::Equals) => {
            let parsed: Importance = required()?.trim().to_ascii_lowercase().parse().map_err(|_| "geçersiz önem")?;
            Matcher::Equals(parsed.as_str().to_owned())
        }
        (F::Account, O::Equals) => {
            let text = required()?.trim();
            let parsed = text.parse::<uuid::Uuid>().map_err(|_| "geçersiz hesap kimliği")?;
            Matcher::Equals(parsed.to_string())
        }
        (F::Size | F::HasAttachment | F::Importance | F::Account, op) => {
            return Err(format!("{} alanında {} işleci kullanılamaz", condition.field, op));
        }
        (_, O::GreaterThan | O::LessThan) => {
            return Err(format!("{} işleci yalnız size alanında kullanılır", condition.operator));
        }
        (_, O::Contains) => Matcher::Contains(fold(required()?)),
        (_, O::Equals) => Matcher::Equals(fold(required()?.trim())),
        (_, O::StartsWith) => Matcher::StartsWith(fold(required()?.trim())),
        (_, O::EndsWith) => Matcher::EndsWith(fold(required()?.trim())),
        (_, O::MatchesRegex) => {
            let source = required()?;
            if source.len() > REGEX_SOURCE_LIMIT {
                return Err("düzenli ifade çok uzun".into());
            }
            let regex = RegexBuilder::new(source)
                .case_insensitive(true)
                .size_limit(REGEX_SIZE_LIMIT)
                .dfa_size_limit(REGEX_SIZE_LIMIT)
                .build()
                .map_err(|e| format!("geçersiz düzenli ifade: {e}"))?;
            Matcher::Regex(regex)
        }
    };

    Ok(CompiledCondition { field: condition.field, header_name, negate: condition.negate, matcher })
}

fn validate_action(action: &RuleAction, direction: Direction) -> Result<(), String> {
    match action {
        RuleAction::MoveToFolder(None) | RuleAction::CopyToFolder(None) => Err("hedef klasör silinmiş".into()),
        RuleAction::SetCategory(None) => Err("kategori silinmiş".into()),
        RuleAction::ForwardTo(list) if list.is_empty() => Err("iletilecek adres yok".into()),
        RuleAction::ForwardTo(list) if !list.iter().all(|a| looks_like_address(&a.address)) => {
            Err("geçersiz iletme adresi".into())
        }
        RuleAction::AutoReply { body } if body.trim().is_empty() => Err("boş otomatik yanıt".into()),
        RuleAction::AutoReply { .. } | RuleAction::Delete if direction == Direction::Outgoing => {
            Err(format!("{} giden postada kullanılamaz", action.kind()))
        }
        _ => Ok(()),
    }
}

fn looks_like_address(address: &str) -> bool {
    let address = address.trim();
    match address.rsplit_once('@') {
        Some((local, domain)) => {
            !local.is_empty() && domain.contains('.') && !address.chars().any(|c| c.is_whitespace() || c == ',')
        }
        None => false,
    }
}
