//! Üç değerli koşul değerlendirme.

use crate::compile::{CompiledCondition, Matcher};
use crate::facts::{BodyText, MailFacts};
use crate::model::{ConditionField, MatchMode};
use crate::text::fold;
use rustlook_core::model::EmailAddress;

/// Koşul veya kural sonucu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truth {
    /// Sağlandı.
    True,
    /// Sağlanmadı.
    False,
    /// Karar için gövde gerekli (yalnız başlıklar indirilmiş).
    NeedsBody,
}

impl Truth {
    const fn from_bool(value: bool) -> Self {
        if value { Self::True } else { Self::False }
    }

    const fn not(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            Self::NeedsBody => Self::NeedsBody,
        }
    }
}

/// Koşulları kipine göre birleştirir (Kleene mantığı: bilinen sonuç kısa devre yapar).
pub(crate) fn evaluate_all(mode: MatchMode, conditions: &[CompiledCondition], facts: &MailFacts) -> Truth {
    if conditions.is_empty() {
        return Truth::True;
    }
    let mut unknown = false;
    for condition in conditions {
        match (mode, evaluate(condition, facts)) {
            (MatchMode::All, Truth::False) => return Truth::False,
            (MatchMode::Any, Truth::True) => return Truth::True,
            (_, Truth::NeedsBody) => unknown = true,
            _ => {}
        }
    }
    match (unknown, mode) {
        (true, _) => Truth::NeedsBody,
        (false, MatchMode::All) => Truth::True,
        (false, MatchMode::Any) => Truth::False,
    }
}

/// Tek koşulu değerlendirir.
pub(crate) fn evaluate(condition: &CompiledCondition, facts: &MailFacts) -> Truth {
    let raw = evaluate_positive(condition, facts);
    if condition.negate { raw.not() } else { raw }
}

fn evaluate_positive(condition: &CompiledCondition, facts: &MailFacts) -> Truth {
    let matcher = &condition.matcher;
    match condition.field {
        ConditionField::From => Truth::from_bool(any_address(matcher, facts.from.iter())),
        ConditionField::To => Truth::from_bool(any_address(matcher, facts.to.iter())),
        ConditionField::Cc => Truth::from_bool(any_address(matcher, facts.cc.iter())),
        ConditionField::AnyRecipient => {
            Truth::from_bool(any_address(matcher, facts.to.iter().chain(&facts.cc).chain(&facts.bcc)))
        }
        ConditionField::Subject => Truth::from_bool(matcher.matches_text(&facts.subject)),
        ConditionField::Body => match &facts.body {
            BodyText::Available(text) => Truth::from_bool(matcher.matches_text(text)),
            BodyText::NotLoaded => Truth::NeedsBody,
        },
        ConditionField::Header => {
            let name = condition.header_name.as_deref().unwrap_or_default();
            Truth::from_bool(match matcher {
                Matcher::Exists => facts.header_values(name).next().is_some(),
                other => facts.header_values(name).any(|value| other.matches_text(value)),
            })
        }
        ConditionField::Size => Truth::from_bool(matcher.matches_number(facts.size_bytes)),
        ConditionField::HasAttachment => Truth::from_bool(matcher.matches_bool(facts.has_attachments)),
        ConditionField::Importance => Truth::from_bool(matcher.matches_text(facts.importance.as_str())),
        ConditionField::Account => Truth::from_bool(matcher.matches_text(&facts.account_id.to_string())),
    }
}

/// Adres koşulu: adres veya görünen ad eşleşirse doğru. `exists` = en az bir adres.
fn any_address<'a>(matcher: &Matcher, mut addresses: impl Iterator<Item = &'a EmailAddress>) -> bool {
    if matches!(matcher, Matcher::Exists) {
        return addresses.next().is_some();
    }
    addresses.any(|address| {
        matcher.matches_text(&address.address) || address.name.as_deref().is_some_and(|name| matcher.matches_text(name))
    })
}

impl Matcher {
    /// Metin karşılaştırması (sabit değerler derlemede katlanmıştır).
    pub(crate) fn matches_text(&self, text: &str) -> bool {
        match self {
            Self::Exists => !text.trim().is_empty(),
            Self::Regex(regex) => regex.is_match(text),
            Self::Contains(needle) => fold(text).contains(needle.as_str()),
            Self::Equals(needle) => fold(text.trim()) == *needle,
            Self::StartsWith(needle) => fold(text.trim_start()).starts_with(needle.as_str()),
            Self::EndsWith(needle) => fold(text.trim_end()).ends_with(needle.as_str()),
            Self::Bool(_) | Self::GreaterThan(_) | Self::LessThan(_) => false,
        }
    }

    pub(crate) fn matches_number(&self, value: u64) -> bool {
        match self {
            Self::GreaterThan(limit) => value > *limit,
            Self::LessThan(limit) => value < *limit,
            Self::Exists => true,
            _ => false,
        }
    }

    pub(crate) fn matches_bool(&self, value: bool) -> bool {
        match self {
            Self::Bool(expected) => value == *expected,
            Self::Exists => value,
            _ => false,
        }
    }
}
