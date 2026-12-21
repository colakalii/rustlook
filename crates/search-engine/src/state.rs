//! Değişken durum filtreleri.
//!
//! `is:unread`, `is:flagged`, `in:inbox`, `category:kırmızı` gibi koşullar
//! tantivy'ye yazılmaz (her bayrak değişikliğinde gövdeyi yeniden indekslemek
//! gerekirdi). Arama, aday e-postaların durumunu [`MessageStateSource`] ile
//! toplu okuyup bu filtreleri bellekte uygular.

use rustlook_core::DomainResult;
use rustlook_core::ids::{AccountId, FolderId, MessageId};
use std::collections::HashMap;

/// Bir e-postanın aramaya konu olan değişken durumu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageState {
    /// Hesap.
    pub account_id: AccountId,
    /// Klasör.
    pub folder_id: FolderId,
    /// Klasör rolü (`inbox`, `sent`, ... ; özel klasörde `None`).
    pub folder_role: Option<String>,
    /// Klasör görünen adı.
    pub folder_name: String,
    /// Okundu.
    pub read: bool,
    /// Bayraklı.
    pub flagged: bool,
    /// Yanıtlandı.
    pub answered: bool,
    /// Taslak.
    pub draft: bool,
    /// Kategori adları.
    pub categories: Vec<String>,
}

/// Aday e-postaların durumunu toplu okuyan port (üretimde okuma havuzu).
#[async_trait::async_trait]
pub trait MessageStateSource: Send + Sync + 'static {
    /// Verilen e-postaların durumları. Haritada olmayan e-posta silinmiş veya
    /// silinmeyi bekliyor kabul edilir ve sonuçlardan çıkarılır (indeks henüz
    /// güncellenmemiş olsa bile).
    async fn states(&self, ids: &[MessageId]) -> DomainResult<HashMap<MessageId, MessageState>>;
}

/// Durum ifadesi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateExpr {
    /// Okundu = değer.
    Read(bool),
    /// Bayraklı = değer.
    Flagged(bool),
    /// Yanıtlandı = değer.
    Answered(bool),
    /// Taslak = değer.
    Draft(bool),
    /// Klasör rolü veya adı (katlanmış).
    InFolder(String),
    /// Kategori adı (katlanmış).
    Category(String),
    /// Değil.
    Not(Box<StateExpr>),
    /// Hepsi.
    And(Vec<StateExpr>),
    /// Herhangi biri.
    Or(Vec<StateExpr>),
}

impl StateExpr {
    /// Durumu değerlendirir.
    #[must_use]
    pub fn matches(&self, state: &MessageState) -> bool {
        match self {
            Self::Read(v) => state.read == *v,
            Self::Flagged(v) => state.flagged == *v,
            Self::Answered(v) => state.answered == *v,
            Self::Draft(v) => state.draft == *v,
            Self::InFolder(name) => {
                state.folder_role.as_deref().is_some_and(|role| role == name) || fold(&state.folder_name) == *name
            }
            Self::Category(name) => state.categories.iter().any(|c| fold(c) == *name),
            Self::Not(inner) => !inner.matches(state),
            Self::And(items) => items.iter().all(|i| i.matches(state)),
            Self::Or(items) => items.iter().any(|i| i.matches(state)),
        }
    }
}

/// Klasör/kategori adı karşılaştırması için katlama (analyzer ile aynı kurallar,
/// ama belirteçlere bölmeden).
#[must_use]
pub fn fold(value: &str) -> String {
    crate::analyzer::terms(value).join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> MessageState {
        MessageState {
            account_id: AccountId::new(),
            folder_id: FolderId::new(),
            folder_role: Some("inbox".into()),
            folder_name: "Gelen Kutusu".into(),
            read: false,
            flagged: true,
            answered: false,
            draft: false,
            categories: vec!["Kırmızı Kategori".into()],
        }
    }

    #[test]
    fn evaluates_state_expressions() {
        let s = state();
        assert!(StateExpr::Read(false).matches(&s));
        assert!(StateExpr::InFolder("inbox".into()).matches(&s));
        assert!(StateExpr::InFolder(fold("GELEN kutusu")).matches(&s));
        assert!(StateExpr::Category(fold("kirmizi kategori")).matches(&s));
        assert!(StateExpr::Or(vec![StateExpr::Read(true), StateExpr::Flagged(true)]).matches(&s));
        assert!(!StateExpr::Not(Box::new(StateExpr::Flagged(true))).matches(&s));
        assert!(!StateExpr::And(vec![StateExpr::Read(false), StateExpr::Draft(true)]).matches(&s));
    }
}
