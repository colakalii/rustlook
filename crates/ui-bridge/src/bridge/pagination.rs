//! İmleçli sayfalama: UI'ya opak metin imleç verilir.
//!
//! İmleç, önceki sayfanın son öğesinin `(received_at, id)` çiftidir; liste
//! `OFFSET` kullanmadığı için sayfa atlama O(log n)'dir ve araya yeni e-posta
//! girdiğinde sayfalar kaymaz (sanal kaydırma için şart). Biçim sürümlüdür
//! (`v1.`); UI imleci yorumlamaz, olduğu gibi geri yollar.

use rustlook_core::ids::MessageId;
use rustlook_core::{DomainError, DomainResult};
use serde::{Deserialize, Serialize};
use storage_sync::db::read_pool::{Page, PageCursor};

const PREFIX: &str = "v1.";

/// Opak imleci üretir.
#[must_use]
pub fn encode(cursor: &PageCursor) -> String {
    format!("{PREFIX}{}.{}", cursor.received_at, cursor.id.as_uuid().simple())
}

/// Opak imleci çözer.
///
/// # Errors
/// Biçim tanınmazsa [`DomainError::Validation`].
pub fn decode(text: &str) -> DomainResult<PageCursor> {
    let invalid = || DomainError::Validation("geçersiz sayfa imleci".into());
    let rest = text.strip_prefix(PREFIX).ok_or_else(invalid)?;
    let (at, id) = rest.split_once('.').ok_or_else(invalid)?;
    let received_at = at.parse::<i64>().map_err(|_| invalid())?;
    let id = uuid::Uuid::parse_str(id).map_err(|_| invalid())?;
    Ok(PageCursor { received_at, id: MessageId::from_uuid(id) })
}

/// UI'ya giden sayfa.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CursorPage<T> {
    /// Öğeler.
    pub items: Vec<T>,
    /// Sonraki sayfanın imleci; `None` ise son sayfa.
    pub next: Option<String>,
}

impl<T> From<Page<T>> for CursorPage<T> {
    fn from(page: Page<T>) -> Self {
        Self { items: page.items, next: page.next.as_ref().map(encode) }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn roundtrip_and_rejects_garbage() {
        let cursor = PageCursor { received_at: -5, id: MessageId::new() };
        assert_eq!(decode(&encode(&cursor)).unwrap(), cursor);
        for bad in ["", "v1.", "v2.1.x", "v1.abc.0000", "v1.1.zz"] {
            assert!(decode(bad).is_err(), "{bad}");
        }
    }
}
