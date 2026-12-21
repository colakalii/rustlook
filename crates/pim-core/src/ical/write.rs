//! `.ics` yazıcı: etkinlikler (seriler ve istisnalarıyla), görevler, iTIP
//! yanıtları ve uygunluk (`VFREEBUSY`).

use super::Method;
use super::time::{format_utc, time_property, write_vtimezone};
use crate::contentline::{LineWriter, escape, param_value};
use chrono::Datelike;
use chrono_tz::Tz;
use rustlook_core::model::{
    AttendeeRole, AttendeeStatus, EventAttendee, EventRecord, EventStatus, EventVisibility, ShowAs, TaskPriority,
    TaskRecord, TaskStatus,
};
use std::collections::BTreeSet;

const PRODID: &str = "-//OutlookRS//PIM 1.0//TR";

fn begin_calendar(out: &mut LineWriter, method: Option<Method>) {
    out.raw("BEGIN:VCALENDAR");
    out.raw("VERSION:2.0");
    out.raw(&format!("PRODID:{PRODID}"));
    out.raw("CALSCALE:GREGORIAN");
    if let Some(method) = method {
        out.raw(&format!("METHOD:{}", method.as_str()));
    }
}

fn year_of(ms: i64) -> i32 {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms).map_or(1970, |d| d.year())
}

/// Kullanılan saat dilimleri için VTIMEZONE bileşenleri.
fn write_timezones<'a>(out: &mut LineWriter, items: impl Iterator<Item = (&'a str, i64)>) {
    let mut seen = BTreeSet::new();
    for (name, at) in items {
        if name == "UTC" || !seen.insert(name.to_owned()) {
            continue;
        }
        if let Ok(tz) = name.parse::<Tz>() {
            write_vtimezone(out, tz, year_of(at));
        }
    }
}

fn partstat(status: AttendeeStatus) -> &'static str {
    match status {
        AttendeeStatus::NeedsAction => "NEEDS-ACTION",
        AttendeeStatus::Accepted => "ACCEPTED",
        AttendeeStatus::Declined => "DECLINED",
        AttendeeStatus::Tentative => "TENTATIVE",
        AttendeeStatus::Delegated => "DELEGATED",
    }
}

fn role(role: AttendeeRole) -> &'static str {
    match role {
        AttendeeRole::Chair => "CHAIR",
        AttendeeRole::Required => "REQ-PARTICIPANT",
        AttendeeRole::Optional => "OPT-PARTICIPANT",
        AttendeeRole::NonParticipant => "NON-PARTICIPANT",
    }
}

fn attendee_line(a: &EventAttendee) -> String {
    let mut line = format!("ATTENDEE;ROLE={};PARTSTAT={}", role(a.role), partstat(a.status));
    if a.rsvp {
        line.push_str(";RSVP=TRUE");
    }
    if let Some(name) = a.display_name.as_deref().filter(|n| !n.is_empty()) {
        line.push_str(&format!(";CN={}", param_value(name)));
    }
    line.push_str(&format!(":mailto:{}", a.address.trim()));
    line
}

fn busy_status(show_as: ShowAs) -> &'static str {
    match show_as {
        ShowAs::Free => "FREE",
        ShowAs::Tentative => "TENTATIVE",
        ShowAs::Busy => "BUSY",
        ShowAs::OutOfOffice => "OOF",
        ShowAs::WorkingElsewhere => "WORKINGELSEWHERE",
    }
}

fn write_event(out: &mut LineWriter, event: &EventRecord, master_tz: Option<&str>, now_ms: i64) {
    out.raw("BEGIN:VEVENT");
    out.text("UID", &event.ical_uid);
    out.raw(&format!("DTSTAMP:{}", format_utc(now_ms)));
    if let Some(recurrence_id) = event.recurrence_id {
        out.raw(&time_property("RECURRENCE-ID", recurrence_id, master_tz.unwrap_or("UTC"), event.is_all_day));
    }
    out.raw(&time_property("DTSTART", event.start_utc, &event.start_tz, event.is_all_day));
    out.raw(&time_property("DTEND", event.end_utc, &event.end_tz, event.is_all_day));
    if let Some(rrule) = event.rrule.as_deref() {
        // Ham kural; satır sonu veya ':' içeren bozuk değerler yazılmaz.
        if !rrule.contains(['\r', '\n']) {
            out.raw(&format!("RRULE:{rrule}"));
        }
    }
    for (name, values) in [("RDATE", &event.rdates), ("EXDATE", &event.exdates)] {
        for value in values {
            out.raw(&time_property(name, *value, &event.start_tz, event.is_all_day));
        }
    }
    out.text("SUMMARY", &event.summary);
    out.opt_text("DESCRIPTION", event.description.as_deref());
    out.opt_text("LOCATION", event.location.as_deref());
    out.raw(&format!(
        "STATUS:{}",
        match event.status {
            EventStatus::Tentative => "TENTATIVE",
            EventStatus::Confirmed => "CONFIRMED",
            EventStatus::Cancelled => "CANCELLED",
        }
    ));
    out.raw(&format!(
        "CLASS:{}",
        match event.visibility {
            EventVisibility::Public => "PUBLIC",
            EventVisibility::Private => "PRIVATE",
            EventVisibility::Confidential => "CONFIDENTIAL",
        }
    ));
    out.raw(if event.show_as == ShowAs::Free { "TRANSP:TRANSPARENT" } else { "TRANSP:OPAQUE" });
    out.raw(&format!("X-MICROSOFT-CDO-BUSYSTATUS:{}", busy_status(event.show_as)));
    out.raw(&format!("SEQUENCE:{}", event.sequence));
    if let Some(organizer) = event.organizer.as_deref() {
        let name = event
            .attendees
            .iter()
            .find(|a| a.is_organizer)
            .and_then(|a| a.display_name.as_deref())
            .map(|n| format!(";CN={}", param_value(n)))
            .unwrap_or_default();
        out.raw(&format!("ORGANIZER{name}:mailto:{organizer}"));
    }
    for attendee in event.attendees.iter().filter(|a| !a.is_organizer) {
        out.raw(&attendee_line(attendee));
    }
    if let Some(url) = event.online_meeting_url.as_deref() {
        out.raw(&format!("URL:{}", escape(url)));
    }
    out.raw("END:VEVENT");
}

/// Etkinlikleri `.ics` olarak yazar. `events` seri ana kayıtlarını ve
/// istisnalarını içerebilir; istisnaların `RECURRENCE-ID`'si ana kaydın
/// diliminde yazılır. Kullanılan her dilim için `VTIMEZONE` eklenir.
#[must_use]
pub fn write_events(method: Option<Method>, events: &[EventRecord], now_ms: i64) -> String {
    let mut out = LineWriter::new();
    begin_calendar(&mut out, method);
    write_timezones(
        &mut out,
        events.iter().filter(|e| !e.is_all_day).flat_map(|e| [(e.start_tz.as_str(), e.start_utc), (e.end_tz.as_str(), e.end_utc)]),
    );
    for event in events {
        let master_tz = event
            .series_master_id
            .and_then(|m| events.iter().find(|e| e.id == m))
            .map(|m| m.start_tz.as_str());
        write_event(&mut out, event, master_tz, now_ms);
    }
    out.raw("END:VCALENDAR");
    out.finish()
}

/// iTIP `REPLY`: yalnız yanıt veren katılımcıyı içerir (RFC 5546 §3.2.3).
#[must_use]
pub fn write_reply(event: &EventRecord, me: &EventAttendee, comment: Option<&str>, now_ms: i64) -> String {
    let mut out = LineWriter::new();
    begin_calendar(&mut out, Some(Method::Reply));
    out.raw("BEGIN:VEVENT");
    out.text("UID", &event.ical_uid);
    out.raw(&format!("DTSTAMP:{}", format_utc(now_ms)));
    if let Some(recurrence_id) = event.recurrence_id {
        out.raw(&format!("RECURRENCE-ID:{}", format_utc(recurrence_id)));
    }
    out.raw(&format!("SEQUENCE:{}", event.sequence));
    out.raw(&format!("DTSTART:{}", format_utc(event.start_utc)));
    out.raw(&format!("DTEND:{}", format_utc(event.end_utc)));
    out.text("SUMMARY", &event.summary);
    if let Some(organizer) = event.organizer.as_deref() {
        out.raw(&format!("ORGANIZER:mailto:{organizer}"));
    }
    let mut attendee = me.clone();
    attendee.rsvp = false;
    out.raw(&attendee_line(&attendee));
    out.opt_text("COMMENT", comment);
    out.raw("END:VEVENT");
    out.raw("END:VCALENDAR");
    out.finish()
}

/// Görevleri `VTODO` olarak yazar. Üst görev `RELATED-TO` ile (UID = görev kimliği).
#[must_use]
pub fn write_todos(tasks: &[TaskRecord], now_ms: i64) -> String {
    let mut out = LineWriter::new();
    begin_calendar(&mut out, None);
    write_timezones(&mut out, tasks.iter().filter_map(|t| Some((t.due_tz.as_deref()?, t.due_at?))));
    for task in tasks {
        out.raw("BEGIN:VTODO");
        out.raw(&format!("UID:{}", task.id));
        out.raw(&format!("DTSTAMP:{}", format_utc(now_ms)));
        out.text("SUMMARY", &task.title);
        out.opt_text("DESCRIPTION", task.body.as_deref());
        if let Some(start) = task.start_at {
            out.raw(&format!("DTSTART:{}", format_utc(start)));
        }
        if let Some(due) = task.due_at {
            out.raw(&time_property("DUE", due, task.due_tz.as_deref().unwrap_or("UTC"), false));
        }
        if let Some(done) = task.completed_at {
            out.raw(&format!("COMPLETED:{}", format_utc(done)));
        }
        out.raw(&format!(
            "STATUS:{}",
            match task.status {
                TaskStatus::Completed => "COMPLETED",
                TaskStatus::InProgress | TaskStatus::Waiting => "IN-PROCESS",
                TaskStatus::Deferred => "CANCELLED",
                TaskStatus::NotStarted => "NEEDS-ACTION",
            }
        ));
        out.raw(&format!(
            "PRIORITY:{}",
            match task.priority {
                TaskPriority::High => 1,
                TaskPriority::Normal => 5,
                TaskPriority::Low => 9,
            }
        ));
        if let Some(rrule) = task.rrule.as_deref().filter(|r| !r.contains(['\r', '\n'])) {
            out.raw(&format!("RRULE:{rrule}"));
        }
        if let Some(parent) = task.parent_task_id {
            out.raw(&format!("RELATED-TO;RELTYPE=PARENT:{parent}"));
        }
        out.raw("END:VTODO");
    }
    out.raw("END:VCALENDAR");
    out.finish()
}

/// Uygunluk yanıtı (`VFREEBUSY`, `METHOD:REPLY` veya yayın).
#[must_use]
pub fn write_freebusy(
    method: Option<Method>,
    attendee: &str,
    range: (i64, i64),
    busy: &[super::BusyPeriod],
    now_ms: i64,
) -> String {
    let mut out = LineWriter::new();
    begin_calendar(&mut out, method);
    out.raw("BEGIN:VFREEBUSY");
    out.raw(&format!("DTSTAMP:{}", format_utc(now_ms)));
    out.raw(&format!("ATTENDEE:mailto:{}", attendee.trim()));
    out.raw(&format!("DTSTART:{}", format_utc(range.0)));
    out.raw(&format!("DTEND:{}", format_utc(range.1)));
    for period in busy {
        let kind = match period.show_as {
            ShowAs::Free => continue,
            ShowAs::Tentative => "BUSY-TENTATIVE",
            ShowAs::OutOfOffice => "BUSY-UNAVAILABLE",
            ShowAs::Busy | ShowAs::WorkingElsewhere => "BUSY",
        };
        out.raw(&format!("FREEBUSY;FBTYPE={kind}:{}/{}", format_utc(period.start), format_utc(period.end)));
    }
    out.raw("END:VFREEBUSY");
    out.raw("END:VCALENDAR");
    out.finish()
}
