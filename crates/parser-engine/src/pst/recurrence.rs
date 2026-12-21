//! Randevu tekrar deseni (`PidLidAppointmentRecur`, [MS-OXOCAL] 2.2.1.44)
//! ayrıştırıcısı ve RRULE üretimi.
//!
//! Zamanlar yerel duvar saatidir (1601'den beri dakika); UTC'ye çevirmek için
//! randevunun saat dilimi gerekir, bu yüzden çıktı yerel tarih/saat taşır.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime};
use rustlook_core::{DomainError, DomainResult};

/// Değiştirilmiş tek oluşum (istisna).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PstException {
    /// Özgün oluşumun yerel başlangıcı.
    pub original_start: NaiveDateTime,
    /// Yeni yerel başlangıç.
    pub start: NaiveDateTime,
    /// Yeni yerel bitiş.
    pub end: NaiveDateTime,
    /// Değişen konu (ANSI baytlar; kod sayfasıyla çözülür).
    pub subject: Option<Vec<u8>>,
    /// Değişen konum.
    pub location: Option<Vec<u8>>,
    /// Değişen meşguliyet (`PidLidBusyStatus`).
    pub busy_status: Option<u32>,
}

/// Ayrıştırılmış tekrar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PstRecurrence {
    /// RRULE (DTSTART'sız; yerel saatle yorumlanır).
    pub rrule: String,
    /// Serinin ilk yerel başlangıcı.
    pub first_start: NaiveDateTime,
    /// Oluşum süresi (dakika).
    pub duration_minutes: i64,
    /// Silinen oluşumların yerel başlangıçları (değiştirilenler hariç).
    pub deleted: Vec<NaiveDateTime>,
    /// Değiştirilen oluşumlar.
    pub exceptions: Vec<PstException>,
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Cursor<'_> {
    fn u16(&mut self) -> DomainResult<u16> {
        let bytes: [u8; 2] = self.data.get(self.pos..self.pos + 2).and_then(|b| b.try_into().ok()).ok_or_else(truncated)?;
        self.pos += 2;
        Ok(u16::from_le_bytes(bytes))
    }

    fn u32(&mut self) -> DomainResult<u32> {
        let bytes: [u8; 4] = self.data.get(self.pos..self.pos + 4).and_then(|b| b.try_into().ok()).ok_or_else(truncated)?;
        self.pos += 4;
        Ok(u32::from_le_bytes(bytes))
    }

    fn bytes(&mut self, len: usize) -> DomainResult<Vec<u8>> {
        let bytes = self.data.get(self.pos..self.pos + len).ok_or_else(truncated)?;
        self.pos += len;
        Ok(bytes.to_vec())
    }
}

fn truncated() -> DomainError {
    DomainError::Validation("tekrar deseni kesik".into())
}

/// 1601-01-01'den beri dakika → yerel tarih-saat.
fn minutes_to_local(minutes: u32) -> Option<NaiveDateTime> {
    NaiveDate::from_ymd_opt(1601, 1, 1)?.and_hms_opt(0, 0, 0)?.checked_add_signed(Duration::minutes(i64::from(minutes)))
}

const DAYS: [&str; 7] = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"];

fn byday(mask: u32) -> String {
    DAYS.iter().enumerate().filter(|(i, _)| mask & (1 << i) != 0).map(|(_, d)| *d).collect::<Vec<_>>().join(",")
}

const MAX_INSTANCES: u32 = 10_000;

/// Deseni ayrıştırır.
///
/// # Errors
/// Yapı kesik veya desteklenmeyen (Hicri takvim) desen.
pub fn parse(blob: &[u8]) -> DomainResult<PstRecurrence> {
    let mut c = Cursor { data: blob, pos: 0 };
    let _reader = c.u16()?;
    let _writer = c.u16()?;
    let frequency = c.u16()?;
    let pattern = c.u16()?;
    let calendar = c.u16()?;
    let _first = c.u32()?;
    let period = c.u32()?;
    let _sliding = c.u32()?;
    if calendar != 0 && calendar != 1 {
        return Err(DomainError::Validation("Gregoryen olmayan takvim tekrarı desteklenmiyor".into()));
    }
    let (mask, nth_or_day) = match pattern {
        0x0 => (0, 0),
        0x1 => (c.u32()?, 0),
        0x2 | 0x4 => (0, c.u32()?),
        0x3 => (c.u32()?, c.u32()?),
        _ => return Err(DomainError::Validation("desteklenmeyen tekrar deseni (Hicri)".into())),
    };
    let end_type = c.u32()?;
    let count = c.u32()?;
    let first_dow = c.u32()?;
    let deleted_count = c.u32()?.min(MAX_INSTANCES);
    let mut deleted_dates = Vec::new();
    for _ in 0..deleted_count {
        deleted_dates.push(c.u32()?);
    }
    let modified_count = c.u32()?.min(MAX_INSTANCES);
    let mut modified_dates = Vec::new();
    for _ in 0..modified_count {
        modified_dates.push(c.u32()?);
    }
    let start_date = c.u32()?;
    let end_date = c.u32()?;
    // AppointmentRecurrencePattern eki.
    let _reader2 = c.u32()?;
    let _writer2 = c.u32()?;
    let start_offset = c.u32()?;
    let end_offset = c.u32()?;
    let exception_count = c.u16()?;

    let start_day = minutes_to_local(start_date).ok_or_else(truncated)?;
    let first_start = start_day + Duration::minutes(i64::from(start_offset));
    let duration_minutes = i64::from(end_offset) - i64::from(start_offset);

    let mut parts: Vec<String> = Vec::new();
    match (frequency, pattern) {
        (0x200A, 0x0) => {
            parts.push("FREQ=DAILY".into());
            let days = (period / 1440).max(1);
            if days > 1 {
                parts.push(format!("INTERVAL={days}"));
            }
        }
        (0x200A | 0x200B, 0x1) => {
            parts.push("FREQ=WEEKLY".into());
            if frequency == 0x200B && period > 1 {
                parts.push(format!("INTERVAL={period}"));
            }
            parts.push(format!("BYDAY={}", byday(mask)));
        }
        (0x200C | 0x200D, 0x2 | 0x4) => {
            let yearly = period % 12 == 0 && period >= 12;
            parts.push(if yearly { "FREQ=YEARLY".into() } else { "FREQ=MONTHLY".into() });
            let interval = if yearly { period / 12 } else { period };
            if interval > 1 {
                parts.push(format!("INTERVAL={interval}"));
            }
            if yearly {
                parts.push(format!("BYMONTH={}", start_day.month()));
            }
            if pattern == 0x4 || nth_or_day >= 31 {
                parts.push("BYMONTHDAY=-1".into());
            } else {
                parts.push(format!("BYMONTHDAY={nth_or_day}"));
            }
        }
        (0x200C | 0x200D, 0x3) => {
            let yearly = period % 12 == 0 && period >= 12;
            parts.push(if yearly { "FREQ=YEARLY".into() } else { "FREQ=MONTHLY".into() });
            let interval = if yearly { period / 12 } else { period };
            if interval > 1 {
                parts.push(format!("INTERVAL={interval}"));
            }
            if yearly {
                parts.push(format!("BYMONTH={}", start_day.month()));
            }
            parts.push(format!("BYDAY={}", byday(mask)));
            parts.push(format!("BYSETPOS={}", if nth_or_day >= 5 { -1 } else { i64::from(nth_or_day) }));
        }
        _ => return Err(DomainError::Validation(format!("bilinmeyen tekrar sıklığı {frequency:#x}/{pattern:#x}"))),
    }
    match end_type {
        0x2021 => {
            let until = minutes_to_local(end_date).ok_or_else(truncated)? + Duration::minutes(i64::from(start_offset));
            parts.push(format!("UNTIL={}", until.format("%Y%m%dT%H%M%S")));
        }
        0x2022 => parts.push(format!("COUNT={}", count.max(1))),
        _ => {}
    }
    if first_dow != 1 && first_dow < 7 && parts.iter().any(|p| p.starts_with("FREQ=WEEKLY")) {
        parts.push(format!("WKST={}", DAYS.get(first_dow as usize).copied().unwrap_or("MO")));
    }

    let mut exceptions = Vec::new();
    for _ in 0..exception_count.min(u16::try_from(MAX_INSTANCES).unwrap_or(u16::MAX)) {
        let start = minutes_to_local(c.u32()?).ok_or_else(truncated)?;
        let end = minutes_to_local(c.u32()?).ok_or_else(truncated)?;
        let original_start = minutes_to_local(c.u32()?).ok_or_else(truncated)?;
        let flags = c.u16()?;
        let mut exception = PstException { original_start, start, end, subject: None, location: None, busy_status: None };
        if flags & 0x0001 != 0 {
            let _len = c.u16()?;
            let len2 = c.u16()?;
            exception.subject = Some(c.bytes(usize::from(len2))?);
        }
        if flags & 0x0002 != 0 {
            c.u32()?; // MeetingType
        }
        if flags & 0x0004 != 0 {
            c.u32()?; // ReminderDelta
        }
        if flags & 0x0008 != 0 {
            c.u32()?; // ReminderSet
        }
        if flags & 0x0010 != 0 {
            let _len = c.u16()?;
            let len2 = c.u16()?;
            exception.location = Some(c.bytes(usize::from(len2))?);
        }
        if flags & 0x0020 != 0 {
            exception.busy_status = Some(c.u32()?);
        }
        if flags & 0x0040 != 0 {
            c.u32()?; // Attachment
        }
        if flags & 0x0080 != 0 {
            c.u32()?; // SubType
        }
        if flags & 0x0100 != 0 {
            c.u32()?; // AppointmentColor
        }
        exceptions.push(exception);
    }

    // Silinen tarihler değiştirilenleri de içerir; değiştirilenler istisna kaydı olur.
    let modified_days: Vec<NaiveDate> = exceptions.iter().map(|e| e.original_start.date()).collect();
    let deleted = deleted_dates
        .into_iter()
        .filter_map(minutes_to_local)
        .filter(|d| !modified_days.contains(&d.date()))
        .map(|d| d + Duration::minutes(i64::from(start_offset)))
        .collect();
    let _ = modified_dates;
    Ok(PstRecurrence { rrule: parts.join(";"), first_start, duration_minutes, deleted, exceptions })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minutes(y: i32, m: u32, d: u32) -> u32 {
        let base = NaiveDate::from_ymd_opt(1601, 1, 1).and_then(|b| b.and_hms_opt(0, 0, 0));
        let date = NaiveDate::from_ymd_opt(y, m, d).and_then(|d| d.and_hms_opt(0, 0, 0));
        match (base, date) {
            (Some(b), Some(d)) => u32::try_from((d - b).num_minutes()).unwrap_or(0),
            _ => 0,
        }
    }

    /// Haftalık Pzt+Çar 09:00–10:00, 10 oluşum, bir silinen ve bir değiştirilen oluşum.
    fn weekly_blob() -> Vec<u8> {
        let mut b = Vec::new();
        let push16 = |b: &mut Vec<u8>, v: u16| b.extend_from_slice(&v.to_le_bytes());
        let push32 = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
        push16(&mut b, 0x3004);
        push16(&mut b, 0x3004);
        push16(&mut b, 0x200B);
        push16(&mut b, 0x1);
        push16(&mut b, 0);
        push32(&mut b, 0);
        push32(&mut b, 1);
        push32(&mut b, 0);
        push32(&mut b, 0b000_1010); // MO, WE
        push32(&mut b, 0x2022);
        push32(&mut b, 10);
        push32(&mut b, 1);
        push32(&mut b, 2); // silinen: 6 Oca ve 11 Oca
        push32(&mut b, minutes(2027, 1, 6));
        push32(&mut b, minutes(2027, 1, 11));
        push32(&mut b, 1);
        push32(&mut b, minutes(2027, 1, 11));
        push32(&mut b, minutes(2027, 1, 4));
        push32(&mut b, minutes(2027, 2, 3));
        push32(&mut b, 0x3006);
        push32(&mut b, 0x3009);
        push32(&mut b, 540);
        push32(&mut b, 600);
        push16(&mut b, 1);
        push32(&mut b, minutes(2027, 1, 11) + 660);
        push32(&mut b, minutes(2027, 1, 11) + 720);
        push32(&mut b, minutes(2027, 1, 11) + 540);
        push16(&mut b, 0x0001 | 0x0010);
        push16(&mut b, 6);
        push16(&mut b, 5);
        b.extend_from_slice(b"Ozel!");
        push16(&mut b, 5);
        push16(&mut b, 4);
        b.extend_from_slice(b"Oda3");
        b
    }

    #[test]
    fn weekly_with_exception() -> DomainResult<()> {
        let r = parse(&weekly_blob())?;
        assert_eq!(r.rrule, "FREQ=WEEKLY;BYDAY=MO,WE;COUNT=10");
        assert_eq!(r.first_start.to_string(), "2027-01-04 09:00:00");
        assert_eq!(r.duration_minutes, 60);
        assert_eq!(r.deleted.iter().map(ToString::to_string).collect::<Vec<_>>(), vec!["2027-01-06 09:00:00"]);
        assert_eq!(r.exceptions.len(), 1);
        let e = &r.exceptions[0];
        assert_eq!((e.original_start.to_string(), e.start.to_string()), ("2027-01-11 09:00:00".into(), "2027-01-11 11:00:00".into()));
        assert_eq!(e.subject.as_deref(), Some(&b"Ozel!"[..]));
        assert_eq!(e.location.as_deref(), Some(&b"Oda3"[..]));
        assert!(parse(&weekly_blob()[..30]).is_err());
        Ok(())
    }
}
