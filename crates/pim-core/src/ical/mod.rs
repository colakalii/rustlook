//! RFC 5545 iCalendar içe/dışa aktarımı.
//!
//! - [`parse_calendar`]: `.ics` metnini [`IcsCalendar`]'a ayrıştırır (VEVENT,
//!   VTODO, VFREEBUSY, VALARM, VTIMEZONE yedekleri). Tanınmayan bileşen ve
//!   özellikler atlanır, saat dilimi sorunları uyarı olarak raporlanır.
//! - [`write`](mod@write): etkinlik, görev ve iTIP yanıtlarını `.ics` olarak yazar.
//! - [`time`]: tarih/saat, süre ve `VTIMEZONE` yardımcıları.

mod parse;
pub mod time;
pub mod write;

pub use parse::{ParseOptions, event_end_ms, parse_calendar};
pub use time::IcalTime;

use chrono::Duration;
use rustlook_core::model::{AttendeeRole, AttendeeStatus, EventStatus, EventVisibility, ShowAs, TaskPriority, TaskStatus};

/// iTIP yöntemi (`METHOD`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// Yayın (yöntemsiz dosya veya `PUBLISH`).
    Publish,
    /// Davet veya güncelleme.
    Request,
    /// Katılımcı yanıtı.
    Reply,
    /// İptal.
    Cancel,
    /// Güncel sürüm isteği.
    Refresh,
    /// Karşı öneri.
    Counter,
    /// Karşı öneriyi reddetme.
    DeclineCounter,
    /// Seriye oluşum ekleme.
    Add,
}

impl Method {
    /// `METHOD` değerinden (bilinmeyen = `Publish`).
    #[must_use]
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_uppercase().as_str() {
            "REQUEST" => Self::Request,
            "REPLY" => Self::Reply,
            "CANCEL" => Self::Cancel,
            "REFRESH" => Self::Refresh,
            "COUNTER" => Self::Counter,
            "DECLINECOUNTER" => Self::DeclineCounter,
            "ADD" => Self::Add,
            _ => Self::Publish,
        }
    }

    /// `METHOD` değeri.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Publish => "PUBLISH",
            Self::Request => "REQUEST",
            Self::Reply => "REPLY",
            Self::Cancel => "CANCEL",
            Self::Refresh => "REFRESH",
            Self::Counter => "COUNTER",
            Self::DeclineCounter => "DECLINECOUNTER",
            Self::Add => "ADD",
        }
    }
}

/// Ayrıştırılmış katılımcı/düzenleyen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcsPerson {
    /// Adres (`mailto:` atılmış).
    pub address: String,
    /// `CN`.
    pub name: Option<String>,
    /// `ROLE`.
    pub role: AttendeeRole,
    /// `PARTSTAT`.
    pub status: AttendeeStatus,
    /// `RSVP=TRUE`.
    pub rsvp: bool,
}

/// Ayrıştırılmış `VEVENT`.
#[derive(Debug, Clone, PartialEq)]
pub struct IcsEvent {
    /// `UID`.
    pub uid: String,
    /// `RECURRENCE-ID` (istisnaysa).
    pub recurrence_id: Option<IcalTime>,
    /// `SUMMARY`.
    pub summary: String,
    /// `DESCRIPTION`.
    pub description: Option<String>,
    /// `LOCATION`.
    pub location: Option<String>,
    /// `DTSTART`.
    pub start: IcalTime,
    /// `DTEND` (yoksa `duration` veya varsayılan).
    pub end: Option<IcalTime>,
    /// `DURATION`.
    pub duration: Option<Duration>,
    /// `RRULE` (ham).
    pub rrule: Option<String>,
    /// `RDATE`.
    pub rdates: Vec<IcalTime>,
    /// `EXDATE`.
    pub exdates: Vec<IcalTime>,
    /// `STATUS`.
    pub status: EventStatus,
    /// `TRANSP` / `X-MICROSOFT-CDO-BUSYSTATUS`.
    pub show_as: ShowAs,
    /// `CLASS`.
    pub visibility: EventVisibility,
    /// `ORGANIZER`.
    pub organizer: Option<IcsPerson>,
    /// `ATTENDEE`.
    pub attendees: Vec<IcsPerson>,
    /// `SEQUENCE`.
    pub sequence: u32,
    /// `DTSTAMP` (UTC ms).
    pub dtstamp: Option<i64>,
    /// Çevrim içi toplantı (`URL`, `X-MICROSOFT-SKYPETEAMSMEETINGURL`, `CONFERENCE`).
    pub meeting_url: Option<String>,
    /// `CATEGORIES`.
    pub categories: Vec<String>,
    /// `VALARM` tetikleyicileri: başlangıçtan kaç dakika önce.
    pub alarms_minutes_before: Vec<i64>,
}

/// Ayrıştırılmış `VTODO`.
#[derive(Debug, Clone, PartialEq)]
pub struct IcsTodo {
    /// `UID`.
    pub uid: String,
    /// `SUMMARY`.
    pub summary: String,
    /// `DESCRIPTION`.
    pub description: Option<String>,
    /// `DTSTART`.
    pub start: Option<IcalTime>,
    /// `DUE`.
    pub due: Option<IcalTime>,
    /// `COMPLETED` (UTC ms).
    pub completed: Option<i64>,
    /// `STATUS`.
    pub status: TaskStatus,
    /// `PRIORITY` (1–4 yüksek, 5 normal, 6–9 düşük).
    pub priority: TaskPriority,
    /// `RRULE`.
    pub rrule: Option<String>,
    /// `RELATED-TO` (üst görevin UID'i).
    pub parent_uid: Option<String>,
    /// `CATEGORIES`.
    pub categories: Vec<String>,
}

/// `VFREEBUSY` dönemi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusyPeriod {
    /// Başlangıç (UTC ms).
    pub start: i64,
    /// Bitiş (UTC ms).
    pub end: i64,
    /// Tür.
    pub show_as: ShowAs,
}

/// Ayrıştırılmış `VFREEBUSY`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcsFreeBusy {
    /// Kimin uygunluğu.
    pub attendee: Option<String>,
    /// Aralık başlangıcı.
    pub start: Option<i64>,
    /// Aralık bitişi.
    pub end: Option<i64>,
    /// Dolu dönemler.
    pub busy: Vec<BusyPeriod>,
}

/// Ayrıştırılmış takvim nesnesi.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IcsCalendar {
    /// `METHOD` (yoksa `None`).
    pub method: Option<Method>,
    /// `PRODID`.
    pub prodid: Option<String>,
    /// Etkinlikler (ana kayıtlar ve istisnalar karışık, belge sırasıyla).
    pub events: Vec<IcsEvent>,
    /// Görevler.
    pub todos: Vec<IcsTodo>,
    /// Uygunluk bilgileri.
    pub freebusy: Vec<IcsFreeBusy>,
    /// Atlanan veya varsayımla düzeltilen öğeler.
    pub warnings: Vec<String>,
}
