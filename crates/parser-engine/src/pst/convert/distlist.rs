//! PST dağıtım listesi (`IPM.DistList`) → üye listesi.
//!
//! Outlook üyeleri iki paralel çok değerli ikili özellikte tutar
//! (`PSETID_Address`):
//!
//! - `PidLidDistributionListOneOffMembers` (0x8054): her üye için tek seferlik
//!   giriş kimliği (`OneOffEntryId`, MS-OXCDATA 2.2.5.1): görünen ad, adres
//!   türü ve adres.
//! - `PidLidDistributionListMembers` (0x8055): aynı sırayla sarılmış giriş
//!   kimliği (`WrappedEntryId`, MS-OXOCNTC 2.2.2.2.4.1). Üye bir kişi ise iç
//!   kimliğin son 4 baytı PST'deki kişinin düğüm kimliğidir (NID).
//!
//! Tek seferlik kimliği bozuk olan üye atlanır ve uyarı verilir.

use super::super::PstItem;
use super::super::props::{PSETID_ADDRESS, PropValue};
use super::plain_body;

/// `PidLidDistributionListName`.
const LID_NAME: u32 = 0x8053;
/// `PidLidDistributionListOneOffMembers`.
const LID_ONE_OFF: u32 = 0x8054;
/// `PidLidDistributionListMembers`.
const LID_MEMBERS: u32 = 0x8055;
/// Tek seferlik giriş kimliği sağlayıcısı `{812B1FA4-BEA3-1019-9D6E-00DD010F5402}`.
const ONE_OFF_PROVIDER: [u8; 16] = [0x81, 0x2B, 0x1F, 0xA4, 0xBE, 0xA3, 0x10, 0x19, 0x9D, 0x6E, 0x00, 0xDD, 0x01, 0x0F, 0x54, 0x02];
/// Sarılmış giriş kimliği sağlayıcısı `{D3AD91C0-9D51-11CF-A4A9-00AA0047FAA4}`.
const WRAPPED_PROVIDER: [u8; 16] = [0xC0, 0x91, 0xAD, 0xD3, 0x51, 0x9D, 0xCF, 0x11, 0xA4, 0xA9, 0x00, 0xAA, 0x00, 0x47, 0xFA, 0xA4];
/// Tek seferlik kimlikte Unicode bayrağı (`MAPI_UNICODE`).
const ONE_OFF_UNICODE: u16 = 0x8000;
/// Sarılmış kimlikte "kişi" türü (alt 4 bit): 3 = kişi, 4 = kişi grubu.
const WRAPPED_CONTACT: u8 = 3;

/// Dağıtım listesi üyesi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PstDistMember {
    /// Görünen ad.
    pub display_name: Option<String>,
    /// E-posta adresi.
    pub address: String,
    /// Üye PST'deki bir kişi ise kişinin düğüm kimliği.
    pub contact_key: Option<u32>,
}

/// Dönüştürülmüş dağıtım listesi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PstDistList {
    /// Ad.
    pub name: String,
    /// Not.
    pub notes: Option<String>,
    /// Üyeler (sıralı).
    pub members: Vec<PstDistMember>,
    /// Kategoriler.
    pub categories: Vec<String>,
    /// Okunamayan üyeler için uyarılar.
    pub warnings: Vec<String>,
}

/// Dağıtım listesini dönüştürür.
#[must_use]
pub fn distribution_list(item: &PstItem, codepage: u16) -> PstDistList {
    let props = &item.props;
    let name = props
        .named_text(PSETID_ADDRESS, LID_NAME)
        .or_else(|| props.text(0x3001))
        .or_else(|| props.text(0x0037))
        .map_or_else(|| "Dağıtım listesi".to_owned(), |n| n.trim().to_owned());
    let list = |lid| match props.get_named(PSETID_ADDRESS, lid) {
        Some(PropValue::BinaryList(list)) => list.as_slice(),
        _ => &[],
    };
    let one_offs = list(LID_ONE_OFF);
    let wrapped = list(LID_MEMBERS);
    let mut members = Vec::with_capacity(one_offs.len());
    let mut warnings = Vec::new();
    for (index, entry) in one_offs.iter().enumerate() {
        match parse_one_off(entry) {
            Some((display_name, address)) => {
                let contact_key = wrapped.get(index).and_then(|w| wrapped_contact_nid(w));
                members.push(PstDistMember { display_name, address, contact_key });
            }
            None => warnings.push(format!("{name}: {}. üye okunamadı", index + 1)),
        }
    }
    PstDistList { name, notes: plain_body(props, codepage), members, categories: super::categories(props), warnings }
}

/// Bayt okuyucu.
struct Cursor<'a> {
    data: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.data.len() < n {
            return None;
        }
        let (head, tail) = self.data.split_at(n);
        self.data = tail;
        Some(head)
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2).and_then(|b| b.try_into().ok()).map(u16::from_le_bytes)
    }

    /// Sıfırla biten UTF-16LE metin.
    fn wide(&mut self) -> Option<String> {
        let mut units = Vec::new();
        loop {
            let unit = self.u16()?;
            if unit == 0 {
                return Some(String::from_utf16_lossy(&units));
            }
            units.push(unit);
        }
    }

    /// Sıfırla biten 8 bit metin (adres alanları ASCII; ad Latin-1 varsayılır).
    fn narrow(&mut self) -> Option<String> {
        let end = self.data.iter().position(|b| *b == 0)?;
        let text = self.take(end)?.iter().map(|b| char::from(*b)).collect();
        self.take(1)?;
        Some(text)
    }
}

/// `OneOffEntryId` → (görünen ad, adres). SMTP dışı veya adressiz giriş `None`.
fn parse_one_off(entry: &[u8]) -> Option<(Option<String>, String)> {
    let mut cursor = Cursor { data: entry };
    cursor.take(4)?;
    if cursor.take(16)? != ONE_OFF_PROVIDER {
        return None;
    }
    cursor.u16()?;
    let flags = cursor.u16()?;
    let mut text = || if flags & ONE_OFF_UNICODE != 0 { cursor.wide() } else { cursor.narrow() };
    let display_name = text()?;
    let address_type = text()?;
    let address = text()?;
    let address = address.trim();
    if address.is_empty() || (!address_type.eq_ignore_ascii_case("SMTP") && !address.contains('@')) {
        return None;
    }
    let display_name = Some(display_name.trim().to_owned()).filter(|n| !n.is_empty() && n != address);
    Some((display_name, address.to_owned()))
}

/// `WrappedEntryId` bir kişiyi gösteriyorsa iç kimliğin son 4 baytı (NID).
fn wrapped_contact_nid(entry: &[u8]) -> Option<u32> {
    let mut cursor = Cursor { data: entry };
    cursor.take(4)?;
    if cursor.take(16)? != WRAPPED_PROVIDER {
        return None;
    }
    let kind = *cursor.take(1)?.first()?;
    if kind & 0x0F != WRAPPED_CONTACT {
        return None;
    }
    let tail = cursor.data.get(cursor.data.len().checked_sub(4)?..)?;
    Some(u32::from_le_bytes(tail.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pst::props::{NamedId, PropBag};

    fn one_off(name: &str, kind: &str, address: &str) -> Vec<u8> {
        let mut out = vec![0; 4];
        out.extend_from_slice(&ONE_OFF_PROVIDER);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(ONE_OFF_UNICODE | 0x0190).to_le_bytes());
        for text in [name, kind, address] {
            for unit in text.encode_utf16().chain([0]) {
                out.extend_from_slice(&unit.to_le_bytes());
            }
        }
        out
    }

    fn wrapped(kind: u8, nid: u32) -> Vec<u8> {
        let mut out = vec![0; 4];
        out.extend_from_slice(&WRAPPED_PROVIDER);
        out.push(kind);
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&[0x11; 16]);
        out.extend_from_slice(&nid.to_le_bytes());
        out
    }

    #[test]
    fn members_with_contact_links() {
        let mut props = PropBag::new();
        props
            .set(0x001A, PropValue::Text("IPM.DistList".into()))
            .set_named(PSETID_ADDRESS, NamedId::Lid(LID_NAME), PropValue::Text("Ekip".into()))
            .set_named(
                PSETID_ADDRESS,
                NamedId::Lid(LID_ONE_OFF),
                PropValue::BinaryList(vec![
                    one_off("Ayşe Yılmaz", "SMTP", "ayse@example.com"),
                    one_off("", "SMTP", "bob@example.com"),
                    vec![1, 2, 3],
                ]),
            )
            .set_named(PSETID_ADDRESS, NamedId::Lid(LID_MEMBERS), PropValue::BinaryList(vec![wrapped(0xB3, 0x2_0044), wrapped(0, 1)]));
        let item = PstItem { folder: 1, key: 2, props, recipients: Vec::new(), attachments: Vec::new() };
        let list = distribution_list(&item, 1254);
        assert_eq!(list.name, "Ekip");
        assert_eq!(list.members.len(), 2);
        assert_eq!(list.members[0].display_name.as_deref(), Some("Ayşe Yılmaz"));
        assert_eq!(list.members[0].contact_key, Some(0x2_0044));
        assert_eq!(list.members[1].display_name, None);
        assert_eq!(list.members[1].contact_key, None);
        assert_eq!(list.warnings.len(), 1);
    }

    #[test]
    fn ansi_one_off() {
        let mut entry = vec![0; 4];
        entry.extend_from_slice(&ONE_OFF_PROVIDER);
        entry.extend_from_slice(&[0, 0, 0, 0]);
        entry.extend_from_slice(b"Bob\0SMTP\0bob@example.com\0");
        assert_eq!(parse_one_off(&entry), Some((Some("Bob".into()), "bob@example.com".into())));
        assert_eq!(parse_one_off(&entry[..entry.len() - 1]), None);
    }
}
