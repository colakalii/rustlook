//! Kural modeli.
//!
//! Metin gösterimleri (`as_str`) `0003_rules_sync_search.sql` içindeki `CHECK`
//! kısıtlarıyla birebir aynıdır; depolama katmanı satırları bu tiplere çevirir.

use rustlook_core::DomainError;
use rustlook_core::ids::{AccountId, CategoryId, FolderId, RuleId};
use rustlook_core::model::{EmailAddress, Importance};
use std::fmt;
use std::str::FromStr;

/// Veritabanında `TEXT` + `CHECK (... IN (...))` olarak saklanan kapalı enum'lar.
macro_rules! text_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident => $text:literal ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $( $(#[$vmeta])* $variant ),+
        }

        impl $name {
            /// Tüm değerler (bildirim sırasıyla).
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// Veritabanı gösterimi.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }

        impl FromStr for $name {
            type Err = DomainError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $($text => Ok(Self::$variant),)+
                    other => Err(DomainError::Integrity(format!(
                        "{} için bilinmeyen değer: {other}",
                        stringify!($name)
                    ))),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

text_enum! {
    /// Kuralın uygulandığı akış.
    pub enum Direction {
        /// Gelen posta (senkronizasyonla alınan).
        Incoming => "incoming",
        /// Giden posta (gönderim kuyruğuna girerken).
        Outgoing => "outgoing",
    }
}

text_enum! {
    /// Koşulların birleştirilmesi.
    pub enum MatchMode {
        /// Tüm koşullar (VE).
        All => "all",
        /// Herhangi bir koşul (VEYA).
        Any => "any",
    }
}

text_enum! {
    /// Koşulun baktığı alan.
    pub enum ConditionField {
        /// Gönderen (ad veya adres).
        From => "from",
        /// `To` alıcıları.
        To => "to",
        /// `Cc` alıcıları.
        Cc => "cc",
        /// `To`, `Cc` ve (giden postada) `Bcc`.
        AnyRecipient => "any_recipient",
        /// Konu.
        Subject => "subject",
        /// Düz metin gövde (yerelde yoksa [`crate::Truth::NeedsBody`]).
        Body => "body",
        /// Adı verilen başlık (birden fazla değer: herhangi biri).
        Header => "header",
        /// Boyut (bayt).
        Size => "size",
        /// Ek var mı.
        HasAttachment => "has_attachment",
        /// Önem.
        Importance => "importance",
        /// Hesap kimliği.
        Account => "account",
    }
}

text_enum! {
    /// Karşılaştırma işleci.
    pub enum Operator {
        /// İçerir (büyük/küçük harf duyarsız).
        Contains => "contains",
        /// Eşittir (büyük/küçük harf duyarsız).
        Equals => "equals",
        /// İle başlar.
        StartsWith => "starts_with",
        /// İle biter.
        EndsWith => "ends_with",
        /// Düzenli ifade (büyük/küçük harf duyarsız, doğrusal zamanlı `regex`).
        MatchesRegex => "matches_regex",
        /// Büyüktür (yalnız `size`).
        GreaterThan => "greater_than",
        /// Küçüktür (yalnız `size`).
        LessThan => "less_than",
        /// Var / boş değil.
        Exists => "exists",
    }
}

text_enum! {
    /// Eylem türü (`rule_actions.action`).
    pub enum RuleActionKind {
        /// Klasöre taşı.
        MoveToFolder => "move_to_folder",
        /// Klasöre kopyala.
        CopyToFolder => "copy_to_folder",
        /// Sil (Silinmiş Öğeler'e).
        Delete => "delete",
        /// Okundu işaretle.
        MarkRead => "mark_read",
        /// Bayrakla.
        Flag => "flag",
        /// Kategori ata.
        SetCategory => "set_category",
        /// Önem ata.
        SetImportance => "set_importance",
        /// İlet.
        ForwardTo => "forward_to",
        /// Otomatik yanıt.
        AutoReply => "auto_reply",
        /// Masaüstü bildirimi.
        Notify => "notify",
    }
}

/// Tek koşul.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    /// Alan.
    pub field: ConditionField,
    /// İşleç.
    pub operator: Operator,
    /// `field = header` için başlık adı.
    pub header_name: Option<String>,
    /// Karşılaştırılan değer (`exists` için yok).
    pub value: Option<String>,
    /// Sonucu tersine çevir.
    pub negate: bool,
}

impl Condition {
    /// Kısa kurucu.
    #[must_use]
    pub fn new(field: ConditionField, operator: Operator, value: impl Into<String>) -> Self {
        Self { field, operator, header_name: None, value: Some(value.into()), negate: false }
    }

    /// Başlık koşulu.
    #[must_use]
    pub fn header(name: impl Into<String>, operator: Operator, value: Option<String>) -> Self {
        Self { field: ConditionField::Header, operator, header_name: Some(name.into()), value, negate: false }
    }

    /// Tersine çevrilmiş kopya.
    #[must_use]
    pub fn negated(mut self) -> Self {
        self.negate = !self.negate;
        self
    }
}

/// Eylem. Hedefi silinmiş klasör/kategori (`ON DELETE SET NULL`) `None` olarak
/// gelir; derleyici bu eylemi geçersiz olarak raporlar ve atlar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleAction {
    /// Klasöre taşı.
    MoveToFolder(Option<FolderId>),
    /// Klasöre kopyala.
    CopyToFolder(Option<FolderId>),
    /// Sil.
    Delete,
    /// Okundu işaretle.
    MarkRead,
    /// Bayrakla.
    Flag,
    /// Kategori ata.
    SetCategory(Option<CategoryId>),
    /// Önem ata.
    SetImportance(Importance),
    /// Adreslere ilet.
    ForwardTo(Vec<EmailAddress>),
    /// Gönderene otomatik yanıt (şablon metni).
    AutoReply {
        /// Yanıt gövdesi.
        body: String,
    },
    /// Masaüstü bildirimi (isteğe bağlı metin).
    Notify(Option<String>),
}

impl RuleAction {
    /// Eylemin türü.
    #[must_use]
    pub const fn kind(&self) -> RuleActionKind {
        match self {
            Self::MoveToFolder(_) => RuleActionKind::MoveToFolder,
            Self::CopyToFolder(_) => RuleActionKind::CopyToFolder,
            Self::Delete => RuleActionKind::Delete,
            Self::MarkRead => RuleActionKind::MarkRead,
            Self::Flag => RuleActionKind::Flag,
            Self::SetCategory(_) => RuleActionKind::SetCategory,
            Self::SetImportance(_) => RuleActionKind::SetImportance,
            Self::ForwardTo(_) => RuleActionKind::ForwardTo,
            Self::AutoReply { .. } => RuleActionKind::AutoReply,
            Self::Notify(_) => RuleActionKind::Notify,
        }
    }

    /// `rule_actions` satırından eylem kurar.
    ///
    /// `argument` biçimi: `forward_to` için virgülle ayrılmış adresler,
    /// `set_importance` için `low|normal|high`, `auto_reply` için yanıt metni,
    /// `notify` için isteğe bağlı bildirim metni.
    ///
    /// # Errors
    /// Zorunlu argüman eksik veya geçersizse [`DomainError::Validation`].
    pub fn from_row(
        kind: RuleActionKind,
        target_folder: Option<FolderId>,
        target_category: Option<CategoryId>,
        argument: Option<&str>,
    ) -> Result<Self, DomainError> {
        let argument = argument.map(str::trim).filter(|a| !a.is_empty());
        Ok(match kind {
            RuleActionKind::MoveToFolder => Self::MoveToFolder(target_folder),
            RuleActionKind::CopyToFolder => Self::CopyToFolder(target_folder),
            RuleActionKind::Delete => Self::Delete,
            RuleActionKind::MarkRead => Self::MarkRead,
            RuleActionKind::Flag => Self::Flag,
            RuleActionKind::SetCategory => Self::SetCategory(target_category),
            RuleActionKind::SetImportance => {
                let value = argument.ok_or_else(|| DomainError::Validation("set_importance: değer eksik".into()))?;
                Self::SetImportance(value.parse()?)
            }
            RuleActionKind::ForwardTo => {
                let list = argument.ok_or_else(|| DomainError::Validation("forward_to: adres eksik".into()))?;
                Self::ForwardTo(
                    list.split([',', ';'])
                        .map(str::trim)
                        .filter(|a| !a.is_empty())
                        .map(|a| EmailAddress::new(None, a))
                        .collect(),
                )
            }
            RuleActionKind::AutoReply => Self::AutoReply {
                body: argument
                    .ok_or_else(|| DomainError::Validation("auto_reply: yanıt metni eksik".into()))?
                    .to_owned(),
            },
            RuleActionKind::Notify => Self::Notify(argument.map(str::to_owned)),
        })
    }

    /// Veritabanı `argument` sütunu ([`Self::from_row`]'un tersi).
    #[must_use]
    pub fn argument(&self) -> Option<String> {
        match self {
            Self::SetImportance(value) => Some(value.as_str().to_owned()),
            Self::ForwardTo(list) => Some(list.iter().map(|a| a.address.as_str()).collect::<Vec<_>>().join(", ")),
            Self::AutoReply { body } => Some(body.clone()),
            Self::Notify(text) => text.clone(),
            _ => None,
        }
    }
}

/// Kural.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// Kimlik (eşit öncelikte ikinci sıralama anahtarı).
    pub id: RuleId,
    /// `None` = tüm hesaplar.
    pub account_id: Option<AccountId>,
    /// Görünen ad.
    pub name: String,
    /// Akış.
    pub direction: Direction,
    /// Koşul birleştirme.
    pub match_mode: MatchMode,
    /// Küçük önce çalışır.
    pub priority: i64,
    /// Etkin mi.
    pub enabled: bool,
    /// Eşleşirse sonraki kurallar çalışmaz.
    pub stop_processing: bool,
    /// Her düzenlemede artar; idempotentlik anahtarının parçası.
    pub version: i64,
    /// Koşullar (boş = her e-posta eşleşir).
    pub conditions: Vec<Condition>,
    /// Eylemler (sırasıyla).
    pub actions: Vec<RuleAction>,
}

impl Rule {
    /// Varsayılanlarla yeni gelen-posta kuralı.
    #[must_use]
    pub fn incoming(name: impl Into<String>, priority: i64) -> Self {
        Self {
            id: RuleId::new(),
            account_id: None,
            name: name.into(),
            direction: Direction::Incoming,
            match_mode: MatchMode::All,
            priority,
            enabled: true,
            stop_processing: false,
            version: 1,
            conditions: Vec::new(),
            actions: Vec::new(),
        }
    }

    /// Koşul ekler.
    #[must_use]
    pub fn when(mut self, condition: Condition) -> Self {
        self.conditions.push(condition);
        self
    }

    /// Eylem ekler.
    #[must_use]
    pub fn then(mut self, action: RuleAction) -> Self {
        self.actions.push(action);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_texts_roundtrip() {
        for kind in RuleActionKind::ALL {
            assert_eq!(kind.as_str().parse::<RuleActionKind>().ok(), Some(*kind));
        }
        for field in ConditionField::ALL {
            assert_eq!(field.as_str().parse::<ConditionField>().ok(), Some(*field));
        }
        for op in Operator::ALL {
            assert_eq!(op.as_str().parse::<Operator>().ok(), Some(*op));
        }
        assert!("yok".parse::<Direction>().is_err());
    }

    #[test]
    fn action_row_roundtrip() {
        let forward = RuleAction::from_row(RuleActionKind::ForwardTo, None, None, Some("a@x.com; b@y.org,")).ok();
        assert_eq!(
            forward,
            Some(RuleAction::ForwardTo(vec![EmailAddress::new(None, "a@x.com"), EmailAddress::new(None, "b@y.org")]))
        );
        let importance = RuleAction::SetImportance(Importance::High);
        assert_eq!(importance.argument().as_deref(), Some("high"));
        assert!(RuleAction::from_row(RuleActionKind::AutoReply, None, None, Some("  ")).is_err());
        assert!(RuleAction::from_row(RuleActionKind::SetImportance, None, None, Some("acil")).is_err());
    }
}
