//! PST'den bağımsız MAPI özellik torbası.
//!
//! Okuyucu (`outlook-pst`'e bağlı tek modül) her öğeyi bir [`PropBag`]'e
//! çevirir; dönüştürücüler yalnız bu türle çalışır ve sentetik verilerle test
//! edilebilir.

use std::collections::HashMap;

/// MAPI özellik değeri (PST türlerinden bağımsız).
#[derive(Debug, Clone, PartialEq)]
pub enum PropValue {
    /// `PtypBoolean`.
    Bool(bool),
    /// `PtypInteger16/32/64`.
    Int(i64),
    /// `PtypFloating32/64`.
    Float(f64),
    /// `PtypTime` (Unix ms).
    Time(i64),
    /// `PtypString` / `PtypString8` (kod sayfası çözülmüş).
    Text(String),
    /// `PtypBinary`.
    Binary(Vec<u8>),
    /// `PtypGuid` (bellekteki bayt sırası).
    Guid([u8; 16]),
    /// `PtypMultipleString`.
    TextList(Vec<String>),
    /// `PtypMultipleInteger32/64`.
    IntList(Vec<i64>),
    /// `PtypMultipleBinary`.
    BinaryList(Vec<Vec<u8>>),
}

/// Adlandırılmış özellik kimliği.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NamedId {
    /// Sayısal kimlik (`PidLid…`).
    Lid(u32),
    /// Metin kimlik (`PidName…`).
    Name(String),
}

/// Özellik kümesi GUID'i (`PSETID_…`), bellekteki (little-endian) bayt sırası.
pub type PropSet = [u8; 16];

/// `{00062002-0000-0000-C000-000000000046}` gibi bir GUID'in bayt dizisi.
#[must_use]
pub const fn guid(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> PropSet {
    let a = data1.to_le_bytes();
    let b = data2.to_le_bytes();
    let c = data3.to_le_bytes();
    [a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], data4[0], data4[1], data4[2], data4[3], data4[4], data4[5], data4[6], data4[7]]
}

const OLE_TAIL: [u8; 8] = [0xC0, 0, 0, 0, 0, 0, 0, 0x46];
/// `PSETID_Appointment`.
pub const PSETID_APPOINTMENT: PropSet = guid(0x0006_2002, 0, 0, OLE_TAIL);
/// `PSETID_Task`.
pub const PSETID_TASK: PropSet = guid(0x0006_2003, 0, 0, OLE_TAIL);
/// `PSETID_Address`.
pub const PSETID_ADDRESS: PropSet = guid(0x0006_2004, 0, 0, OLE_TAIL);
/// `PSETID_Common`.
pub const PSETID_COMMON: PropSet = guid(0x0006_2008, 0, 0, OLE_TAIL);
/// `PSETID_Note` (yapışkan notlar).
pub const PSETID_NOTE: PropSet = guid(0x0006_200E, 0, 0, OLE_TAIL);
/// `PS_MAPI`.
pub const PS_MAPI: PropSet = guid(0x0002_0328, 0, 0, OLE_TAIL);
/// `PS_PUBLIC_STRINGS`.
pub const PS_PUBLIC_STRINGS: PropSet = guid(0x0002_0329, 0, 0, OLE_TAIL);
/// `PSETID_Meeting`.
pub const PSETID_MEETING: PropSet = guid(0x6ED8_DA90, 0x450B, 0x101B, [0x98, 0xDA, 0x00, 0xAA, 0x00, 0x3F, 0x13, 0x05]);

/// Bir MAPI nesnesinin özellikleri.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PropBag {
    tags: HashMap<u16, PropValue>,
    named: HashMap<(PropSet, NamedId), PropValue>,
}

impl PropBag {
    /// Boş torba.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Etiketli özellik ekler.
    pub fn set(&mut self, tag: u16, value: PropValue) -> &mut Self {
        self.tags.insert(tag, value);
        self
    }

    /// Adlandırılmış özellik ekler.
    pub fn set_named(&mut self, set: PropSet, id: NamedId, value: PropValue) -> &mut Self {
        self.named.insert((set, id), value);
        self
    }

    /// Ham değer.
    #[must_use]
    pub fn get(&self, tag: u16) -> Option<&PropValue> {
        self.tags.get(&tag)
    }

    /// Adlandırılmış ham değer.
    #[must_use]
    pub fn get_named(&self, set: PropSet, lid: u32) -> Option<&PropValue> {
        self.named.get(&(set, NamedId::Lid(lid)))
    }

    /// Metin adlı özellik.
    #[must_use]
    pub fn get_named_str(&self, set: PropSet, name: &str) -> Option<&PropValue> {
        self.named.get(&(set, NamedId::Name(name.to_owned())))
    }

    /// Boş olmayan metin.
    #[must_use]
    pub fn text(&self, tag: u16) -> Option<&str> {
        as_text(self.get(tag))
    }

    /// Tamsayı.
    #[must_use]
    pub fn int(&self, tag: u16) -> Option<i64> {
        as_int(self.get(tag))
    }

    /// Mantıksal.
    #[must_use]
    pub fn bool(&self, tag: u16) -> Option<bool> {
        as_bool(self.get(tag))
    }

    /// Zaman (Unix ms).
    #[must_use]
    pub fn time(&self, tag: u16) -> Option<i64> {
        as_time(self.get(tag))
    }

    /// İkili.
    #[must_use]
    pub fn binary(&self, tag: u16) -> Option<&[u8]> {
        match self.get(tag) {
            Some(PropValue::Binary(b)) => Some(b),
            _ => None,
        }
    }

    /// Adlandırılmış metin.
    #[must_use]
    pub fn named_text(&self, set: PropSet, lid: u32) -> Option<&str> {
        as_text(self.get_named(set, lid))
    }

    /// Adlandırılmış tamsayı.
    #[must_use]
    pub fn named_int(&self, set: PropSet, lid: u32) -> Option<i64> {
        as_int(self.get_named(set, lid))
    }

    /// Adlandırılmış mantıksal.
    #[must_use]
    pub fn named_bool(&self, set: PropSet, lid: u32) -> Option<bool> {
        as_bool(self.get_named(set, lid))
    }

    /// Adlandırılmış zaman.
    #[must_use]
    pub fn named_time(&self, set: PropSet, lid: u32) -> Option<i64> {
        as_time(self.get_named(set, lid))
    }

    /// Adlandırılmış ikili.
    #[must_use]
    pub fn named_binary(&self, set: PropSet, lid: u32) -> Option<&[u8]> {
        match self.get_named(set, lid) {
            Some(PropValue::Binary(b)) => Some(b),
            _ => None,
        }
    }

    /// Kategoriler (`PidNameKeywords`).
    #[must_use]
    pub fn keywords(&self) -> Vec<String> {
        match self.get_named_str(PS_PUBLIC_STRINGS, "Keywords") {
            Some(PropValue::TextList(list)) => list.iter().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect(),
            Some(PropValue::Text(text)) => text.split([',', ';']).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect(),
            _ => Vec::new(),
        }
    }
}

fn as_text(value: Option<&PropValue>) -> Option<&str> {
    match value {
        Some(PropValue::Text(t)) if !t.trim().is_empty() => Some(t.as_str()),
        _ => None,
    }
}

fn as_int(value: Option<&PropValue>) -> Option<i64> {
    match value {
        Some(PropValue::Int(i)) => Some(*i),
        Some(PropValue::Bool(b)) => Some(i64::from(*b)),
        _ => None,
    }
}

fn as_bool(value: Option<&PropValue>) -> Option<bool> {
    match value {
        Some(PropValue::Bool(b)) => Some(*b),
        Some(PropValue::Int(i)) => Some(*i != 0),
        _ => None,
    }
}

fn as_time(value: Option<&PropValue>) -> Option<i64> {
    match value {
        Some(PropValue::Time(t)) => Some(*t),
        _ => None,
    }
}

/// `FILETIME` (1601'den beri 100 ns) → Unix ms. Outlook'un “tarih yok”
/// değeri (4501-01-01) ve aralık dışı değerler `None`.
#[must_use]
pub fn filetime_to_unix_ms(filetime: i64) -> Option<i64> {
    const EPOCH_DIFF_MS: i64 = 11_644_473_600_000;
    const NONE_DATE: i64 = 0x0CB3_4557_A3DD_4000; // 4501-01-01
    if filetime <= 0 || filetime >= NONE_DATE {
        return None;
    }
    Some(filetime / 10_000 - EPOCH_DIFF_MS)
}

/// Windows kod sayfasıyla kodlanmış baytları çözer (sondaki NUL atılır;
/// bilinmeyen kod sayfası Windows-1252 sayılır).
#[must_use]
pub fn decode_codepage(bytes: &[u8], codepage: u16) -> String {
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    let encoding = match codepage {
        1250 => encoding_rs::WINDOWS_1250,
        1251 => encoding_rs::WINDOWS_1251,
        1252 | 20127 | 28591 => encoding_rs::WINDOWS_1252,
        1253 => encoding_rs::WINDOWS_1253,
        1254 | 28599 => encoding_rs::WINDOWS_1254,
        28592 => encoding_rs::ISO_8859_2,
        28595 => encoding_rs::ISO_8859_5,
        20866 => encoding_rs::KOI8_R,
        50220..=50222 => encoding_rs::ISO_2022_JP,
        51932 => encoding_rs::EUC_JP,
        1200 => encoding_rs::UTF_16LE,
        1255 => encoding_rs::WINDOWS_1255,
        1256 => encoding_rs::WINDOWS_1256,
        1257 => encoding_rs::WINDOWS_1257,
        1258 => encoding_rs::WINDOWS_1258,
        874 => encoding_rs::WINDOWS_874,
        932 => encoding_rs::SHIFT_JIS,
        936 => encoding_rs::GBK,
        949 => encoding_rs::EUC_KR,
        950 => encoding_rs::BIG5,
        65001 => encoding_rs::UTF_8,
        _ => encoding_rs::WINDOWS_1252,
    };
    encoding.decode(bytes).0.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guid_layout_and_filetime() {
        assert_eq!(PSETID_APPOINTMENT[..4], [0x02, 0x20, 0x06, 0x00]);
        // 2027-01-04T06:00:00Z
        assert_eq!(filetime_to_unix_ms(1_799_042_400_000 * 10_000 + 116_444_736_000_000_000), Some(1_799_042_400_000));
        assert_eq!(filetime_to_unix_ms(0), None);
    }

    #[test]
    fn bag_accessors() {
        let mut bag = PropBag::new();
        bag.set(0x0037, PropValue::Text("Konu".into()))
            .set(0x0E07, PropValue::Int(1))
            .set_named(PS_PUBLIC_STRINGS, NamedId::Name("Keywords".into()), PropValue::TextList(vec!["Müşteri".into(), " ".into()]));
        assert_eq!(bag.text(0x0037), Some("Konu"));
        assert_eq!(bag.bool(0x0E07), Some(true));
        assert_eq!(bag.keywords(), vec!["Müşteri"]);
        assert_eq!(bag.text(0x1000), None);
    }
}
