//! Uzak uygunluk (Free/Busy): Graph `getSchedule` ve EWS
//! `GetUserAvailability` için ortak port.
//!
//! Sonuçlar UTC milisaniyedir; kişi bazında hata (ör. dış alan adı, izin
//! yok) tüm isteği düşürmez, o kişinin `error` alanına yazılır.

use rustlook_core::DomainResult;

/// Dönem durumu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BusyStatus {
    /// Boş.
    Free,
    /// Belirsiz.
    Tentative,
    /// Meşgul.
    Busy,
    /// Ofis dışında.
    OutOfOffice,
    /// Başka yerde çalışıyor.
    WorkingElsewhere,
    /// Bilinmiyor.
    Unknown,
}

impl BusyStatus {
    /// Graph/EWS metninden (büyük/küçük harf duyarsız).
    #[must_use]
    pub fn parse(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "free" => Self::Free,
            "tentative" => Self::Tentative,
            "busy" => Self::Busy,
            "oof" | "outofoffice" => Self::OutOfOffice,
            "workingelsewhere" => Self::WorkingElsewhere,
            _ => Self::Unknown,
        }
    }
}

/// Dolu dönem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AvailabilityWindow {
    /// Başlangıç (UTC ms).
    pub start_ms: i64,
    /// Bitiş (UTC ms).
    pub end_ms: i64,
    /// Durum.
    pub status: BusyStatus,
}

/// Bir katılımcının uygunluğu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttendeeAvailability {
    /// Adres.
    pub address: String,
    /// Boş olmayan dönemler.
    pub busy: Vec<AvailabilityWindow>,
    /// Bu kişi için sunucu hatası.
    pub error: Option<String>,
}

/// Uzak uygunluk servisi.
#[async_trait::async_trait]
pub trait AvailabilityService: Send + Sync + 'static {
    /// `[from_ms, to_ms)` aralığında katılımcıların dolu dönemleri (girdi sırasıyla).
    async fn availability(&self, addresses: &[String], from_ms: i64, to_ms: i64) -> DomainResult<Vec<AttendeeAvailability>>;
}

/// `2026-12-15T09:00:00(.0000000)` (saat dilimsiz = UTC) veya RFC 3339.
pub(crate) fn parse_utc(text: &str) -> Option<i64> {
    let text = text.trim();
    if let Ok(at) = chrono::DateTime::parse_from_rfc3339(text) {
        return Some(at.timestamp_millis());
    }
    chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f").ok().map(|n| n.and_utc().timestamp_millis())
}

/// UTC ms → `2026-12-15T09:00:00`.
pub(crate) fn format_utc(ms: i64) -> Option<String> {
    chrono::DateTime::from_timestamp_millis(ms).map(|at| at.format("%Y-%m-%dT%H:%M:%S").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_statuses() {
        assert_eq!(parse_utc("1970-01-01T00:00:01.0000000"), Some(1000));
        assert_eq!(parse_utc("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(format_utc(1000).as_deref(), Some("1970-01-01T00:00:01"));
        assert_eq!(BusyStatus::parse("OOF"), BusyStatus::OutOfOffice);
        assert_eq!(BusyStatus::parse("NoData"), BusyStatus::Unknown);
    }
}
