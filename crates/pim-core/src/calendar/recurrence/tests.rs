use super::*;
use chrono::{NaiveDate, TimeZone};
use chrono_tz::Tz;
use rustlook_core::ids::{CalendarId, EventId};
use rustlook_core::model::{EventVisibility, MyResponse, ShowAs};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

fn at(tz: Tz, y: i32, m: u32, d: u32, h: u32) -> i64 {
    tz.from_local_datetime(&NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(h, 0, 0).unwrap())
        .single()
        .unwrap()
        .timestamp_millis()
}

pub(crate) fn event(start: i64, end: i64, tz: &str, rrule: Option<&str>) -> EventRecord {
    EventRecord {
        id: EventId::new(),
        calendar_id: CalendarId::new(),
        series_master_id: None,
        remote_id: None,
        ical_uid: "uid-1".into(),
        recurrence_id: None,
        summary: "Toplantı".into(),
        description: None,
        location: None,
        start_utc: start,
        end_utc: end,
        start_tz: tz.into(),
        end_tz: tz.into(),
        is_all_day: false,
        rrule: rrule.map(str::to_owned),
        rdates: Vec::new(),
        exdates: Vec::new(),
        status: EventStatus::Confirmed,
        show_as: ShowAs::Busy,
        visibility: EventVisibility::Public,
        organizer: None,
        my_response: MyResponse::None,
        sequence: 0,
        online_meeting_url: None,
        source_message_id: None,
        ics_blob: None,
        etag: None,
        attendees: Vec::new(),
        categories: Vec::new(),
    }
}

fn exception(master: &EventRecord, recurrence_id: i64, start: i64, end: i64) -> EventRecord {
    let mut e = event(start, end, &master.start_tz, None);
    e.series_master_id = Some(master.id);
    e.recurrence_id = Some(recurrence_id);
    e
}

#[test]
fn weekly_keeps_local_time_across_dst() {
    let berlin = Tz::Europe__Berlin;
    let start = at(berlin, 2026, 3, 17, 9);
    let master = event(start, start + HOUR, "Europe/Berlin", Some("FREQ=WEEKLY;COUNT=4"));
    let out = expand(&master, &[], (start - DAY, start + 60 * DAY), ExpansionLimits::default()).unwrap();
    let locals: Vec<String> = out
        .instances
        .iter()
        .map(|i| chrono::DateTime::<Utc>::from_timestamp_millis(i.start_utc).unwrap().with_timezone(&berlin).format("%m-%d %H:%M").to_string())
        .collect();
    // 29 Mart'ta yaz saati başlar; yerel saat 09:00 kalır, UTC farkı değişir.
    assert_eq!(locals, vec!["03-17 09:00", "03-24 09:00", "03-31 09:00", "04-07 09:00"]);
    assert_eq!(out.instances[2].start_utc - out.instances[1].start_utc, 7 * DAY - HOUR);
    assert!(!out.truncated);
}

#[test]
fn exdate_exceptions_and_cancellations() {
    let ist = Tz::Europe__Istanbul;
    let start = at(ist, 2026, 12, 1, 9);
    let mut master = event(start, start + HOUR, "Europe/Istanbul", Some("FREQ=WEEKLY;UNTIL=20261229T060000Z;BYDAY=TU"));
    master.exdates = vec![start + 14 * DAY];
    let moved = exception(&master, start + 7 * DAY, start + 7 * DAY + 2 * HOUR, start + 7 * DAY + 4 * HOUR);
    let mut cancelled = exception(&master, start + 21 * DAY, start + 21 * DAY, start + 21 * DAY + HOUR);
    cancelled.status = EventStatus::Cancelled;
    let out = expand(&master, &[moved.clone(), cancelled], (start, start + 60 * DAY), ExpansionLimits::default()).unwrap();
    let starts: Vec<(i64, bool)> = out.instances.iter().map(|i| ((i.start_utc - start) / HOUR, i.event_id == moved.id)).collect();
    // 1 Ara (seri), 8 Ara 11:00'e taşındı (istisna), 15 Ara EXDATE, 22 Ara iptal, 29 Ara (UNTIL dahil).
    assert_eq!(starts, vec![(0, false), (7 * 24 + 2, true), (28 * 24, false)]);
}

#[test]
fn window_includes_overlapping_and_respects_limits() {
    let start = at(Tz::UTC, 2026, 1, 1, 22);
    let master = event(start, start + 4 * HOUR, "UTC", Some("FREQ=DAILY"));
    // 2 Ocak 00:00 penceresi, 1 Ocak 22:00–02:00 oluşumunu içerir.
    let out = expand(&master, &[], (start + 2 * HOUR, start + 2 * HOUR + DAY), ExpansionLimits::default()).unwrap();
    assert_eq!(out.instances.first().map(|i| i.start_utc), Some(start));
    assert_eq!(out.instances.len(), 2);

    let limited = expand(&master, &[], (start, start + 400 * DAY), ExpansionLimits { max_instances: 10 }).unwrap();
    assert_eq!(limited.instances.len(), 10);
    assert!(limited.truncated);
}

#[test]
fn monthly_last_friday_and_yearly_all_day() {
    let start = at(Tz::Europe__Istanbul, 2026, 1, 30, 17);
    let master = event(start, start + HOUR, "Europe/Istanbul", Some("FREQ=MONTHLY;BYDAY=-1FR;COUNT=3"));
    let days: Vec<u32> = expand(&master, &[], (start, start + 120 * DAY), ExpansionLimits::default())
        .unwrap()
        .instances
        .iter()
        .map(|i| chrono::Datelike::day(&chrono::DateTime::<Utc>::from_timestamp_millis(i.start_utc).unwrap()))
        .collect();
    assert_eq!(days, vec![30, 27, 27]);

    let birthday = at(Tz::UTC, 2000, 2, 29, 0);
    let mut yearly = event(birthday, birthday + DAY, "UTC", Some("FREQ=YEARLY"));
    yearly.is_all_day = true;
    let out = expand(&yearly, &[], (at(Tz::UTC, 2026, 1, 1, 0), at(Tz::UTC, 2029, 1, 1, 0)), ExpansionLimits::default()).unwrap();
    // 29 Şubat yalnız artık yıllarda (RFC 5545: geçersiz tarih atlanır).
    assert_eq!(out.instances.len(), 1);
}

#[test]
fn single_events_rdates_and_errors() {
    let start = at(Tz::UTC, 2026, 6, 1, 10);
    let mut single = event(start, start + HOUR, "UTC", None);
    single.rdates = vec![start + DAY];
    assert_eq!(expand(&single, &[], (start, start + 10 * DAY), ExpansionLimits::default()).unwrap().instances.len(), 2);

    let mut cancelled = single.clone();
    cancelled.status = EventStatus::Cancelled;
    assert!(expand(&cancelled, &[], (start, start + DAY), ExpansionLimits::default()).unwrap().instances.is_empty());

    let broken = event(start, start + HOUR, "UTC", Some("FREQ=SOMETIMES"));
    assert!(expand(&broken, &[], (start, start + DAY), ExpansionLimits::default()).is_err());
    let master = event(start, start + HOUR, "UTC", Some("FREQ=DAILY;INTERVAL=2"));
    assert_eq!(next_start_after(&master, start, 30 * DAY).unwrap(), Some(start + 2 * DAY));
}
