//! PST görevi (`IPM.Task`) ve yapışkan notu (`IPM.StickyNote`).

use super::super::PstItem;
use super::super::props::{PSETID_COMMON, PSETID_NOTE, PSETID_TASK};
use super::plain_body;
use rustlook_core::model::{TaskPriority, TaskStatus};

/// Dönüştürülmüş görev.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PstTask {
    /// Başlık.
    pub title: String,
    /// Açıklama.
    pub body: Option<String>,
    /// Durum.
    pub status: TaskStatus,
    /// Öncelik (`PidTagImportance`).
    pub priority: TaskPriority,
    /// Başlangıç (UTC ms; Outlook bunu yerel gece yarısı olarak saklar).
    pub start_at: Option<i64>,
    /// Son tarih (UTC ms).
    pub due_at: Option<i64>,
    /// Tamamlanma zamanı.
    pub completed_at: Option<i64>,
    /// Hatırlatıcı zamanı (UTC ms).
    pub reminder_at: Option<i64>,
    /// Tekrarlayan görev mi (desen aktarılmaz; uyarı verilir).
    pub recurring: bool,
    /// Kategoriler.
    pub categories: Vec<String>,
}

/// Görevi dönüştürür.
#[must_use]
pub fn task(item: &PstItem, codepage: u16) -> PstTask {
    let props = &item.props;
    let complete = props.named_bool(PSETID_TASK, 0x811C).unwrap_or(false);
    let status = match props.named_int(PSETID_TASK, 0x8101) {
        _ if complete => TaskStatus::Completed,
        Some(1) => TaskStatus::InProgress,
        Some(2) => TaskStatus::Completed,
        Some(3) => TaskStatus::Waiting,
        Some(4) => TaskStatus::Deferred,
        _ => TaskStatus::NotStarted,
    };
    let priority = match props.int(0x0017) {
        Some(0) => TaskPriority::Low,
        Some(2) => TaskPriority::High,
        _ => TaskPriority::Normal,
    };
    let completed_at = (status == TaskStatus::Completed)
        .then(|| props.named_time(PSETID_TASK, 0x810F).or_else(|| props.time(0x3008)))
        .flatten();
    PstTask {
        title: props.text(0x0037).unwrap_or("(başlıksız)").to_owned(),
        body: plain_body(props, codepage).filter(|b| !b.trim().is_empty()),
        status,
        priority,
        start_at: props.named_time(PSETID_TASK, 0x8104),
        due_at: props.named_time(PSETID_TASK, 0x8105),
        completed_at,
        reminder_at: props.named_bool(PSETID_COMMON, 0x8503).filter(|s| *s).and_then(|_| props.named_time(PSETID_COMMON, 0x8502)),
        recurring: props.named_bool(PSETID_TASK, 0x8126).unwrap_or(false),
        categories: super::categories(props),
    }
}

/// Dönüştürülmüş not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PstNote {
    /// Başlık (konu veya gövdenin ilk satırı).
    pub title: String,
    /// Gövde (düz metin).
    pub body: String,
    /// Renk (`#rrggbb`).
    pub color: Option<String>,
}

/// Notu dönüştürür.
#[must_use]
pub fn note(item: &PstItem, codepage: u16) -> PstNote {
    let props = &item.props;
    let body = plain_body(props, codepage).unwrap_or_default();
    let title = props
        .text(0x0037)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| body.lines().find(|l| !l.trim().is_empty()).map(|l| l.trim().chars().take(80).collect()))
        .unwrap_or_else(|| "(başlıksız not)".to_owned());
    // PidLidNoteColor: 0 mavi, 1 yeşil, 2 pembe, 3 sarı, 4 beyaz.
    let color = match props.named_int(PSETID_NOTE, 0x8B00) {
        Some(0) => Some("#c5e1f9"),
        Some(1) => Some("#cdf3c0"),
        Some(2) => Some("#f7c6dd"),
        Some(3) => Some("#fff7b1"),
        Some(4) => Some("#ffffff"),
        _ => None,
    };
    PstNote { title, body, color: color.map(str::to_owned) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pst::props::{NamedId, PropBag, PropValue};

    #[test]
    fn task_and_note() {
        let mut props = PropBag::new();
        props
            .set(0x0037, PropValue::Text("Rapor yaz".into()))
            .set(0x0017, PropValue::Int(2))
            .set_named(PSETID_TASK, NamedId::Lid(0x8101), PropValue::Int(2))
            .set_named(PSETID_TASK, NamedId::Lid(0x810F), PropValue::Time(5_000))
            .set_named(PSETID_TASK, NamedId::Lid(0x8105), PropValue::Time(9_000));
        let item = PstItem { folder: 1, key: 1, props, recipients: Vec::new(), attachments: Vec::new() };
        let t = task(&item, 1254);
        assert_eq!((t.status, t.priority, t.completed_at, t.due_at), (TaskStatus::Completed, TaskPriority::High, Some(5_000), Some(9_000)));

        let mut props = PropBag::new();
        props.set(0x1000, PropValue::Text("\nAlışveriş\nsüt".into())).set_named(PSETID_NOTE, NamedId::Lid(0x8B00), PropValue::Int(3));
        let n = note(&PstItem { folder: 1, key: 2, props, recipients: Vec::new(), attachments: Vec::new() }, 1254);
        assert_eq!((n.title.as_str(), n.color.as_deref()), ("Alışveriş", Some("#fff7b1")));
    }
}
