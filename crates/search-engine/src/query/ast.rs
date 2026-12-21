//! Sorgu sözdizimi ağacı.

use crate::state::StateExpr;

/// Metin aramasının hedef alanı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextField {
    /// Tüm metin alanları.
    All,
    /// Konu.
    Subject,
    /// Gövde.
    Body,
    /// Gönderen.
    From,
    /// `To`.
    To,
    /// `Cc`/`Bcc`.
    Cc,
    /// Ek adı ve metni.
    Attachment,
}

/// Metin değeri.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextValue {
    /// Tek sözcük (çözümlemeden sonra birden çok terim çıkarsa ifade gibi aranır).
    Word {
        /// Sözcük.
        text: String,
        /// Açık bulanıklık: `kelime~` (otomatik) veya `kelime~1`.
        fuzzy: Option<Fuzzy>,
        /// Önek araması: `fatu*`.
        prefix: bool,
    },
    /// Tırnaklı tam ifade.
    Phrase(String),
}

/// Bulanıklık derecesi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fuzzy {
    /// Sözcük uzunluğuna göre (4-7 harf: 1, 8+: 2).
    Auto,
    /// Levenshtein uzaklığı (0-2).
    Distance(u8),
}

/// Sorgu ifadesi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    /// Metin araması.
    Text {
        /// Alan.
        field: TextField,
        /// Değer.
        value: TextValue,
    },
    /// Ek var/yok.
    HasAttachment(bool),
    /// Tarih aralığı `[from, to)` (epoch ms).
    Date {
        /// Alt sınır (dahil).
        from: Option<i64>,
        /// Üst sınır (hariç).
        to: Option<i64>,
    },
    /// Boyut aralığı `[min, max)` (bayt).
    Size {
        /// Alt sınır (dahil).
        min: Option<u64>,
        /// Üst sınır (hariç).
        max: Option<u64>,
    },
    /// Değişken durum (SQLite'ta değerlendirilir).
    State(StateExpr),
    /// Değil.
    Not(Box<Expr>),
    /// Ve.
    And(Vec<Expr>),
    /// Veya.
    Or(Vec<Expr>),
}

impl Expr {
    /// İfade (alt ifadeleriyle birlikte) durum koşulu içeriyor mu.
    #[must_use]
    pub fn has_state(&self) -> bool {
        match self {
            Self::State(_) => true,
            Self::Not(inner) => inner.has_state(),
            Self::And(items) | Self::Or(items) => items.iter().any(Self::has_state),
            _ => false,
        }
    }

    /// İfade yalnız durum koşullarından mı oluşuyor.
    #[must_use]
    pub fn is_pure_state(&self) -> bool {
        match self {
            Self::State(_) => true,
            Self::Not(inner) => inner.is_pure_state(),
            Self::And(items) | Self::Or(items) => items.iter().all(Self::is_pure_state),
            _ => false,
        }
    }

    /// İfade metin araması içeriyor mu (sıralama varsayılanı için).
    #[must_use]
    pub fn has_text(&self) -> bool {
        match self {
            Self::Text { .. } => true,
            Self::Not(_) => false,
            Self::And(items) | Self::Or(items) => items.iter().any(Self::has_text),
            _ => false,
        }
    }

    /// Saf durum ifadesini [`StateExpr`]'e çevirir.
    pub(crate) fn into_state(self) -> Option<StateExpr> {
        match self {
            Self::State(s) => Some(s),
            Self::Not(inner) => Some(StateExpr::Not(Box::new(inner.into_state()?))),
            Self::And(items) => Some(StateExpr::And(items.into_iter().map(Self::into_state).collect::<Option<_>>()?)),
            Self::Or(items) => Some(StateExpr::Or(items.into_iter().map(Self::into_state).collect::<Option<_>>()?)),
            _ => None,
        }
    }
}
