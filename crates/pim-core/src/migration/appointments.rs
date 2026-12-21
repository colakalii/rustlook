//! PST randevusu → iCalendar etkinlikleri (seri ana kaydı + istisnalar).
//!
//! PST tekrar desenindeki zamanlar randevunun saat dilimindeki duvar
//! saatidir; dilim Windows adından (`Turkey Standard Time`) IANA'ya çevrilir,
//! bulunamazsa standart UTC farkına denk `Etc/GMT±N`, o da yoksa takvimin
//! varsayılan dilimi kullanılır. `UNTIL` RFC 5545 gereği UTC'ye çevrilir.

use crate::ical::{IcalTime, IcsEvent, IcsPerson};
use crate::timezone::{local_to_utc, resolve_tzid, utc_ms_to_local};
use chrono::{Duration, NaiveDateTime};
use chrono_tz::Tz;
use rustlook_core::model::{AttendeeRole, AttendeeStatus, EventStatus, ShowAs};
use parser_engine::pst::convert::PstAppointment;

/// Randevunun saat dilimi ve dilim tahmini yapıldıysa uyarı.
#[must_use]
pub fn zone_of(appointment: &PstAppointment, default_tz: Tz) -> (Tz, Option<String>) {
    if let Some(tz) = appointment.timezone.as_deref().and_then(resolve_tzid) {
        return (tz, None);
    }
    let fallback = appointment.utc_offset_minutes.filter(|m| m % 60 == 0).and_then(|m| {
        let hours = -m / 60;
        let name = if hours == 0 { "Etc/GMT".to_owned() } else { format!("Etc/GMT{hours:+}") };
        name.parse::<Tz>().ok()
    });
    let note = appointment.timezone.as_ref().map(|name| format!("{}: tanınmayan saat dilimi '{name}'", appointment.subject));
    match fallback {
        Some(tz) => (tz, note),
        None => (default_tz, note),
    }
}

fn zoned(local: NaiveDateTime, tz: Tz) -> IcalTime {
    IcalTime::Zoned { local, tz }
}

fn at(ms: i64, tz: Tz, all_day: bool) -> IcalTime {
    match utc_ms_to_local(ms, tz) {
        Some(local) if all_day => IcalTime::Date(local.date_naive()),
        Some(local) => zoned(local.naive_local(), tz),
        None => IcalTime::Utc(ms),
    }
}

fn busy(status: u32) -> ShowAs {
    match status {
        0 => ShowAs::Free,
        1 => ShowAs::Tentative,
        3 => ShowAs::OutOfOffice,
        4 => ShowAs::WorkingElsewhere,
        _ => ShowAs::Busy,
    }
}

/// `UNTIL=yyyymmddThhmmss` (yerel) → UTC `...Z`; tüm gün serilerinde tarih.
fn until_to_utc(rrule: &str, tz: Tz, all_day: bool) -> String {
    rrule
        .split(';')
        .map(|part| match part.strip_prefix("UNTIL=") {
            Some(value) => match NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S") {
                Ok(_) if all_day => format!("UNTIL={}", value.get(..8).unwrap_or(value)),
                Ok(local) => format!("UNTIL={}", local_to_utc(local, tz).format("%Y%m%dT%H%M%SZ")),
                Err(_) => part.to_owned(),
            },
            None => part.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Randevuyu etkinliklere çevirir: ilk öğe ana kayıt (veya tekil etkinlik),
/// sonrakiler değiştirilmiş oluşumlar.
#[must_use]
pub fn to_events(appointment: &PstAppointment, tz: Tz) -> Vec<IcsEvent> {
    let a = appointment;
    let all_day = a.all_day;
    let person = |address: &str, name: Option<&String>, role, status| IcsPerson {
        address: address.to_owned(),
        name: name.cloned(),
        role,
        status,
        rsvp: false,
    };
    let organizer = a.organizer.as_ref().map(|(address, name)| person(address, name.as_ref(), AttendeeRole::Chair, AttendeeStatus::Accepted));
    let attendees: Vec<IcsPerson> = a.attendees.iter().map(|x| person(&x.address, x.name.as_ref(), x.role, x.status)).collect();
    let (start, end, rrule, exdates) = match &a.recurrence {
        Some(r) => {
            let first_end = r.first_start + Duration::minutes(r.duration_minutes.max(0));
            let (start, end) = if all_day {
                (IcalTime::Date(r.first_start.date()), IcalTime::Date(first_end.date().max(r.first_start.date() + Duration::days(1))))
            } else {
                (zoned(r.first_start, tz), zoned(first_end, tz))
            };
            let exdates = r.deleted.iter().map(|d| if all_day { IcalTime::Date(d.date()) } else { zoned(*d, tz) }).collect();
            (start, end, Some(until_to_utc(&r.rrule, tz, all_day)), exdates)
        }
        None => (at(a.start_utc, tz, all_day), at(a.end_utc, tz, all_day), None, Vec::new()),
    };
    let master = IcsEvent {
        uid: a.uid.clone(),
        recurrence_id: None,
        summary: a.subject.clone(),
        description: a.description.clone(),
        location: a.location.clone(),
        start,
        end: Some(end),
        duration: None,
        rrule,
        rdates: Vec::new(),
        exdates,
        status: if a.cancelled { EventStatus::Cancelled } else { EventStatus::Confirmed },
        show_as: a.show_as,
        visibility: a.visibility,
        organizer,
        attendees,
        sequence: 0,
        dtstamp: None,
        meeting_url: None,
        categories: a.categories.clone(),
        alarms_minutes_before: a.reminder_minutes.into_iter().collect(),
    };
    let mut events = Vec::with_capacity(1 + a.recurrence.as_ref().map_or(0, |r| r.exceptions.len()));
    if let Some(r) = &a.recurrence {
        for e in &r.exceptions {
            let mut exception = master.clone();
            exception.rrule = None;
            exception.exdates = Vec::new();
            exception.alarms_minutes_before = Vec::new();
            exception.recurrence_id = Some(if all_day { IcalTime::Date(e.original_start.date()) } else { zoned(e.original_start, tz) });
            exception.start = if all_day { IcalTime::Date(e.start.date()) } else { zoned(e.start, tz) };
            exception.end = Some(if all_day { IcalTime::Date(e.end.date().max(e.start.date() + Duration::days(1))) } else { zoned(e.end, tz) });
            if let Some(subject) = e.subject.as_deref() {
                exception.summary = a.decode(subject);
            }
            if let Some(location) = e.location.as_deref() {
                exception.location = Some(a.decode(location));
            }
            if let Some(status) = e.busy_status {
                exception.show_as = busy(status);
            }
            events.push(exception);
        }
    }
    events.insert(0, master);
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn until_is_converted_to_utc() {
        let tz: Tz = "Europe/Istanbul".parse().unwrap_or(Tz::UTC);
        assert_eq!(until_to_utc("FREQ=DAILY;UNTIL=20270110T090000", tz, false), "FREQ=DAILY;UNTIL=20270110T060000Z");
        assert_eq!(until_to_utc("FREQ=DAILY;UNTIL=20270110T000000", tz, true), "FREQ=DAILY;UNTIL=20270110");
        assert_eq!(until_to_utc("FREQ=WEEKLY;COUNT=3", tz, false), "FREQ=WEEKLY;COUNT=3");
    }
}
