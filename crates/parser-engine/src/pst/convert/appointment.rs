//! PST randevusu (`IPM.Appointment`) → saat diliminden bağımsız ara model.
//!
//! Saat dilimi çözümü ve iCalendar modeline geçiş `pim-core`'dadır; burada
//! Windows dilim adı (`PidLidAppointmentTimeZoneDefinitionStartDisplay`) ve
//! yedek olarak standart UTC farkı (`PidLidTimeZoneStruct`) çıkarılır.

use super::super::PstItem;
use super::super::props::{PSETID_APPOINTMENT, PSETID_COMMON, PSETID_MEETING, PropBag, decode_codepage};
use super::super::recurrence::{self, PstRecurrence};
use super::{plain_body, smtp_address};
use rustlook_core::model::{AttendeeRole, AttendeeStatus, EventVisibility, MyResponse, ShowAs};

/// Katılımcı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PstAttendee {
    /// SMTP adresi.
    pub address: String,
    /// Görünen ad.
    pub name: Option<String>,
    /// Rol.
    pub role: AttendeeRole,
    /// Bilinen yanıt (`PidTagRecipientTrackStatus`).
    pub status: AttendeeStatus,
}

/// Dönüştürülmüş randevu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PstAppointment {
    /// iCalendar UID (`PidLidGlobalObjectId`'den; yoksa çağıranın verdiği yedek).
    pub uid: String,
    /// Konu.
    pub subject: String,
    /// Açıklama (düz metin).
    pub description: Option<String>,
    /// Konum.
    pub location: Option<String>,
    /// Başlangıç (UTC ms).
    pub start_utc: i64,
    /// Bitiş (UTC ms).
    pub end_utc: i64,
    /// Tüm gün mü.
    pub all_day: bool,
    /// Meşguliyet.
    pub show_as: ShowAs,
    /// Windows saat dilimi adı (ör. `Turkey Standard Time`).
    pub timezone: Option<String>,
    /// Dilim adı yoksa standart UTC farkı (dakika, doğu pozitif).
    pub utc_offset_minutes: Option<i32>,
    /// Tekrar deseni (yerel saatlerle).
    pub recurrence: Option<PstRecurrence>,
    /// Tekrar deseni okunamadıysa nedeni (randevu tekil olarak alınır).
    pub recurrence_error: Option<String>,
    /// Hatırlatıcı (başlangıçtan kaç dakika önce).
    pub reminder_minutes: Option<i64>,
    /// Görünürlük.
    pub visibility: EventVisibility,
    /// Kategoriler.
    pub categories: Vec<String>,
    /// Toplantı düzenleyeni (adres, ad).
    pub organizer: Option<(String, Option<String>)>,
    /// Katılımcılar.
    pub attendees: Vec<PstAttendee>,
    /// Benim yanıtım.
    pub my_response: MyResponse,
    /// İptal edilmiş toplantı.
    pub cancelled: bool,
    /// İstisna konuları/konumları için kod sayfası.
    pub codepage: u16,
}

impl PstAppointment {
    /// İstisna metnini (ANSI bayt) çözer.
    #[must_use]
    pub fn decode(&self, bytes: &[u8]) -> String {
        decode_codepage(bytes, self.codepage)
    }
}

/// Randevuyu dönüştürür; başlangıç yoksa `None`.
#[must_use]
pub fn appointment(item: &PstItem, codepage: u16, fallback_uid: &str) -> Option<PstAppointment> {
    let props = &item.props;
    let start_utc = props.named_time(PSETID_APPOINTMENT, 0x820D).or_else(|| props.time(0x0060))?;
    let end_utc = props.named_time(PSETID_APPOINTMENT, 0x820E).or_else(|| props.time(0x0061)).filter(|e| *e >= start_utc).unwrap_or(start_utc);
    let recurring = props.named_bool(PSETID_APPOINTMENT, 0x8223).unwrap_or(false);
    let (recurrence, recurrence_error) = match props.named_binary(PSETID_APPOINTMENT, 0x8216) {
        Some(blob) if recurring => match recurrence::parse(blob) {
            Ok(r) => (Some(r), None),
            Err(e) => (None, Some(e.to_string())),
        },
        _ => (None, None),
    };
    let show_as = match props.named_int(PSETID_APPOINTMENT, 0x8205) {
        Some(0) => ShowAs::Free,
        Some(1) => ShowAs::Tentative,
        Some(3) => ShowAs::OutOfOffice,
        Some(4) => ShowAs::WorkingElsewhere,
        _ => ShowAs::Busy,
    };
    let visibility = match props.int(0x0036) {
        Some(1 | 2) => EventVisibility::Private,
        Some(3) => EventVisibility::Confidential,
        _ => EventVisibility::Public,
    };
    let state = props.named_int(PSETID_APPOINTMENT, 0x8217).unwrap_or(0);
    let is_meeting = state & 0x1 != 0;
    let my_response = match props.named_int(PSETID_APPOINTMENT, 0x8218) {
        Some(1) => MyResponse::Organizer,
        Some(2) => MyResponse::Tentative,
        Some(3) => MyResponse::Accepted,
        Some(4) => MyResponse::Declined,
        Some(5) if is_meeting => MyResponse::NeedsAction,
        _ if is_meeting && state & 0x2 == 0 => MyResponse::Organizer,
        _ => MyResponse::None,
    };
    let organizer = if is_meeting {
        smtp_address(props, 0x5D02, 0x0064, 0x0065)
            .or_else(|| smtp_address(props, 0x5D01, 0x0C1E, 0x0C1F))
            .map(|a| (a, props.text(0x0042).or_else(|| props.text(0x0C1A)).map(str::to_owned)))
    } else {
        None
    };
    let attendees = if is_meeting { attendees(&item.recipients, organizer.as_ref().map(|o| o.0.as_str())) } else { Vec::new() };
    let reminder_minutes = props
        .named_bool(PSETID_COMMON, 0x8503)
        .filter(|set| *set)
        .map(|_| props.named_int(PSETID_COMMON, 0x8501).unwrap_or(15).max(0));
    Some(PstAppointment {
        uid: uid(props).unwrap_or_else(|| fallback_uid.to_owned()),
        subject: props.text(0x0037).unwrap_or_default().to_owned(),
        description: plain_body(props, codepage).filter(|d| !d.trim().is_empty()),
        location: props.named_text(PSETID_APPOINTMENT, 0x8208).map(str::to_owned),
        start_utc,
        end_utc,
        all_day: props.named_bool(PSETID_APPOINTMENT, 0x8215).unwrap_or(false),
        show_as,
        timezone: props.named_binary(PSETID_APPOINTMENT, 0x825E).and_then(tz_key_name),
        utc_offset_minutes: props.named_binary(PSETID_APPOINTMENT, 0x8233).and_then(tz_struct_offset),
        recurrence,
        recurrence_error,
        reminder_minutes,
        visibility,
        categories: super::categories(props),
        organizer,
        attendees,
        my_response,
        cancelled: state & 0x4 != 0,
        codepage,
    })
}

fn attendees(recipients: &[PropBag], organizer: Option<&str>) -> Vec<PstAttendee> {
    let mut out = Vec::new();
    for r in recipients {
        let Some(address) = smtp_address(r, 0x39FE, 0x3002, 0x3003) else { continue };
        // recipOrganizer (0x2) bayrağı veya düzenleyen adresi.
        if r.int(0x5FFD).unwrap_or(0) & 0x2 != 0 || organizer.is_some_and(|o| o.eq_ignore_ascii_case(&address)) {
            continue;
        }
        let role = match r.int(0x0C15).unwrap_or(1) & 0x0F {
            2 => AttendeeRole::Optional,
            3 => AttendeeRole::NonParticipant,
            _ => AttendeeRole::Required,
        };
        let status = match r.int(0x5FFF) {
            Some(2) => AttendeeStatus::Tentative,
            Some(3) => AttendeeStatus::Accepted,
            Some(4) => AttendeeStatus::Declined,
            _ => AttendeeStatus::NeedsAction,
        };
        out.push(PstAttendee { name: r.text(0x3001).map(str::to_owned).filter(|n| *n != address), address, role, status });
    }
    out
}

/// `PidLidGlobalObjectId` / `PidLidCleanGlobalObjectId` → UID ([MS-OXOCAL] 2.2.1.27).
fn uid(props: &PropBag) -> Option<String> {
    let id = props.named_binary(PSETID_MEETING, 0x0023).or_else(|| props.named_binary(PSETID_MEETING, 0x0003))?;
    if id.len() < 40 {
        return None;
    }
    let data = id.get(40..).unwrap_or_default();
    if let Some(rest) = data.strip_prefix(b"vCal-Uid") {
        let text = rest.get(4..).unwrap_or_default();
        let text = text.split(|b| *b == 0).next().unwrap_or_default();
        let uid = String::from_utf8_lossy(text).trim().to_owned();
        if !uid.is_empty() {
            return Some(uid);
        }
    }
    // Örnek tarihi (16..20) sıfırlanmış kimlik serinin tüm oluşumlarında aynıdır.
    let mut clean = id.to_vec();
    for byte in clean.iter_mut().skip(16).take(4) {
        *byte = 0;
    }
    Some(clean.iter().map(|b| format!("{b:02X}")).collect())
}

/// `TZDEFINITION` başlığından dilim adı ([MS-OXOCAL] 2.2.1.41).
fn tz_key_name(blob: &[u8]) -> Option<String> {
    let cch = usize::from(u16::from_le_bytes([*blob.get(6)?, *blob.get(7)?]));
    let bytes = blob.get(8..8 + cch * 2)?;
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    let name = String::from_utf16_lossy(&units).trim().to_owned();
    (!name.is_empty()).then_some(name)
}

/// `TZSTRUCT.lBias` (UTC = yerel + bias) → doğu pozitif dakika.
fn tz_struct_offset(blob: &[u8]) -> Option<i32> {
    let bias = i32::from_le_bytes([*blob.first()?, *blob.get(1)?, *blob.get(2)?, *blob.get(3)?]);
    (-14 * 60..=14 * 60).contains(&bias).then_some(-bias)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pst::props::{NamedId, PropValue};

    fn tz_blob(name: &str) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut b = vec![2, 1, 0, 0, 2, 0];
        b.extend_from_slice(&u16::try_from(units.len()).unwrap_or(0).to_le_bytes());
        for u in units {
            b.extend_from_slice(&u.to_le_bytes());
        }
        b
    }

    #[test]
    fn meeting_with_vcal_uid_and_tz() {
        let mut goid = vec![0_u8; 40];
        goid.extend_from_slice(b"vCal-Uid\x01\x00\x00\x00abc-123@ornek.com\x00");
        let mut props = PropBag::new();
        props
            .set(0x0037, PropValue::Text("Proje".into()))
            .set(0x0042, PropValue::Text("Deniz".into()))
            .set(0x0065, PropValue::Text("deniz@ornek.com".into()))
            .set(0x0064, PropValue::Text("SMTP".into()))
            .set_named(PSETID_APPOINTMENT, NamedId::Lid(0x820D), PropValue::Time(1_799_042_400_000))
            .set_named(PSETID_APPOINTMENT, NamedId::Lid(0x820E), PropValue::Time(1_799_046_000_000))
            .set_named(PSETID_APPOINTMENT, NamedId::Lid(0x8217), PropValue::Int(3))
            .set_named(PSETID_APPOINTMENT, NamedId::Lid(0x8218), PropValue::Int(3))
            .set_named(PSETID_APPOINTMENT, NamedId::Lid(0x8205), PropValue::Int(1))
            .set_named(PSETID_APPOINTMENT, NamedId::Lid(0x825E), PropValue::Binary(tz_blob("Turkey Standard Time")))
            .set_named(PSETID_APPOINTMENT, NamedId::Lid(0x8233), PropValue::Binary((-180_i32).to_le_bytes().to_vec()))
            .set_named(PSETID_COMMON, NamedId::Lid(0x8503), PropValue::Bool(true))
            .set_named(PSETID_COMMON, NamedId::Lid(0x8501), PropValue::Int(10))
            .set_named(PSETID_MEETING, NamedId::Lid(0x0003), PropValue::Binary(goid));
        let mut organizer = PropBag::new();
        organizer.set(0x39FE, PropValue::Text("deniz@ornek.com".into())).set(0x5FFD, PropValue::Int(3));
        let mut attendee = PropBag::new();
        attendee.set(0x39FE, PropValue::Text("ayse@ornek.com".into())).set(0x0C15, PropValue::Int(2)).set(0x5FFF, PropValue::Int(3));
        let item = PstItem { folder: 1, key: 5, props, recipients: vec![organizer, attendee], attachments: Vec::new() };
        let a = appointment(&item, 1254, "yedek").unwrap_or_else(|| panic!("randevu"));
        assert_eq!(a.uid, "abc-123@ornek.com");
        assert_eq!(a.timezone.as_deref(), Some("Turkey Standard Time"));
        assert_eq!(a.utc_offset_minutes, Some(180));
        assert_eq!(a.my_response, MyResponse::Accepted);
        assert_eq!(a.show_as, ShowAs::Tentative);
        assert_eq!(a.reminder_minutes, Some(10));
        assert_eq!(a.organizer.as_ref().map(|o| o.0.as_str()), Some("deniz@ornek.com"));
        assert_eq!(a.attendees.len(), 1);
        assert_eq!(a.attendees.first().map(|x| (x.role, x.status)), Some((AttendeeRole::Optional, AttendeeStatus::Accepted)));
    }

    #[test]
    fn binary_global_id_is_hex_without_instance_date() {
        let mut goid = vec![0x04_u8; 16];
        goid.extend_from_slice(&[0x07, 0xE3, 0x01, 0x0B]);
        goid.extend_from_slice(&[0_u8; 20]);
        goid.extend_from_slice(&[0xAB, 0xCD]);
        let mut props = PropBag::new();
        props
            .set_named(PSETID_APPOINTMENT, NamedId::Lid(0x820D), PropValue::Time(0))
            .set_named(PSETID_MEETING, NamedId::Lid(0x0003), PropValue::Binary(goid));
        let item = PstItem { folder: 1, key: 5, props, recipients: Vec::new(), attachments: Vec::new() };
        let a = appointment(&item, 1254, "yedek").unwrap_or_else(|| panic!("randevu"));
        assert!(a.uid.starts_with("04040404040404040404040404040404000000000000"));
        assert!(a.uid.ends_with("ABCD"));
        assert_eq!(a.my_response, MyResponse::None);
        assert!(a.organizer.is_none());
    }
}
