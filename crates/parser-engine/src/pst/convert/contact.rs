//! PST kişisi (`IPM.Contact`) → [`ContactRecord`].

use super::super::props::PSETID_ADDRESS;
use super::super::{PstAttachmentData, PstItem};
use super::{date_of, plain_body};
use rustlook_core::model::{ContactEmail, ContactPhone, ContactRecord};

/// Dönüştürülmüş kişi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PstContact {
    /// Kişi (kimlik ve adres defteri çağıran tarafından atanır).
    pub record: ContactRecord,
    /// Kişi fotoğrafı (`PidTagAttachmentContactPhoto` işaretli ek).
    pub photo: Option<Vec<u8>>,
    /// Kategoriler.
    pub categories: Vec<String>,
}

/// (adres, adres türü) adlandırılmış özellikleri: Email1–3.
const EMAILS: [(u32, u32); 3] = [(0x8083, 0x8082), (0x8093, 0x8092), (0x80A3, 0x80A2)];
/// (etiket, etiket adı).
const PHONES: [(u16, &str); 8] = [
    (0x3A1C, "cell"),
    (0x3A08, "work"),
    (0x3A09, "home"),
    (0x3A1A, "pref"),
    (0x3A57, "work"),
    (0x3A1F, "other"),
    (0x3A24, "fax"),
    (0x3A2F, "home2"),
];

/// Kişiyi dönüştürür.
#[must_use]
pub fn contact(item: &PstItem, codepage: u16) -> PstContact {
    let props = &item.props;
    let owned = |tag: u16| props.text(tag).map(|s| s.trim().to_owned());
    let given_name = owned(0x3A06);
    let family_name = owned(0x3A11);
    let mut emails = Vec::new();
    for (address_lid, type_lid) in EMAILS {
        let Some(address) = props.named_text(PSETID_ADDRESS, address_lid).map(str::trim) else { continue };
        let kind = props.named_text(PSETID_ADDRESS, type_lid).unwrap_or("SMTP");
        if !address.contains('@') || kind.eq_ignore_ascii_case("EX") && address.starts_with('/') {
            continue;
        }
        if emails.iter().any(|e: &ContactEmail| e.address.eq_ignore_ascii_case(address)) {
            continue;
        }
        emails.push(ContactEmail { address: address.to_owned(), label: None, is_primary: emails.is_empty() });
    }
    let mut phones = Vec::new();
    for (tag, label) in PHONES {
        if let Some(number) = props.text(tag).map(str::trim) {
            phones.push(ContactPhone { number: number.to_owned(), label: Some(label.to_owned()) });
        }
    }
    let display_name = owned(0x3001)
        .filter(|n| !n.is_empty())
        .or_else(|| {
            let joined = [given_name.as_deref(), family_name.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" ");
            (!joined.is_empty()).then_some(joined)
        })
        .or_else(|| owned(0x3A16))
        .or_else(|| emails.first().map(|e| e.address.clone()))
        .unwrap_or_else(|| "(adsız)".to_owned());
    let birthday = props.time(0x3A42).and_then(date_of).map(|d| d.format("%Y-%m-%d").to_string());
    let photo = item.attachments.iter().find_map(|a| match (&a.data, a.props.bool(0x7FFF)) {
        (PstAttachmentData::Bytes(bytes), Some(true)) => Some(bytes.clone()),
        _ => None,
    });
    let record = ContactRecord {
        display_name,
        given_name,
        family_name,
        company: owned(0x3A16),
        job_title: owned(0x3A17),
        birthday,
        notes: plain_body(props, codepage),
        emails,
        phones,
        ..ContactRecord::default()
    };
    PstContact { record, photo, categories: super::categories(props) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pst::PstAttachment;
    use crate::pst::props::{NamedId, PropBag, PropValue};

    #[test]
    fn contact_fields() {
        let mut props = PropBag::new();
        props
            .set(0x3A06, PropValue::Text("Ayşe".into()))
            .set(0x3A11, PropValue::Text("Yılmaz".into()))
            .set(0x3A16, PropValue::Text("Örnek A.Ş.".into()))
            .set(0x3A1C, PropValue::Text("+90 555 000 00 00".into()))
            .set(0x3A42, PropValue::Time(1_799_010_000_000))
            .set(0x1000, PropValue::Text("not".into()))
            .set_named(PSETID_ADDRESS, NamedId::Lid(0x8083), PropValue::Text("ayse@ornek.com".into()))
            .set_named(PSETID_ADDRESS, NamedId::Lid(0x8093), PropValue::Text("AYSE@ornek.com".into()))
            .set_named(PSETID_ADDRESS, NamedId::Lid(0x80A3), PropValue::Text("/o=Org/cn=x".into()));
        let mut photo = PropBag::new();
        photo.set(0x7FFF, PropValue::Bool(true));
        let item = PstItem {
            folder: 1,
            key: 9,
            props,
            recipients: Vec::new(),
            attachments: vec![PstAttachment { props: photo, data: PstAttachmentData::Bytes(vec![0xFF, 0xD8]) }],
        };
        let c = contact(&item, 1254);
        assert_eq!(c.record.display_name, "Ayşe Yılmaz");
        assert_eq!(c.record.emails.len(), 1);
        assert!(c.record.emails.first().is_some_and(|e| e.is_primary));
        assert_eq!(c.record.birthday.as_deref(), Some("2027-01-04"));
        assert_eq!(c.record.phones.first().and_then(|p| p.label.as_deref()), Some("cell"));
        assert_eq!(c.photo, Some(vec![0xFF, 0xD8]));
        assert_eq!(c.record.notes.as_deref(), Some("not"));
    }
}
