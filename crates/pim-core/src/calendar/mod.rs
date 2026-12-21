//! Takvim: tekrar açılımı ve takvim hizmeti.

pub mod recurrence;
pub mod service;

pub use service::{CalendarConfig, CalendarService, ImportReport, record_from_ics};
