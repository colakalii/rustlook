use super::*;
use chrono_tz::Tz;

const OUTLOOK_INVITE: &str = "BEGIN:VCALENDAR\r
METHOD:REQUEST\r
PRODID:Microsoft Exchange Server 2016\r
VERSION:2.0\r
BEGIN:VTIMEZONE\r
TZID:Turkey Standard Time\r
BEGIN:STANDARD\r
DTSTART:16010101T000000\r
TZOFFSETFROM:+0300\r
TZOFFSETTO:+0300\r
END:STANDARD\r
END:VTIMEZONE\r
BEGIN:VTIMEZONE\r
TZID:Ozel Bolge\r
BEGIN:STANDARD\r
DTSTART:16010101T000000\r
TZOFFSETFROM:+0400\r
TZOFFSETTO:+0400\r
END:STANDARD\r
END:VTIMEZONE\r
BEGIN:VEVENT\r
ORGANIZER;CN=Ayşe Yılmaz:mailto:ayse@firma.com.tr\r
ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=Ben:mailto:\r
 ben@ornek.com\r
ATTENDEE;ROLE=OPT-PARTICIPANT;PARTSTAT=ACCEPTED;CN=\"Kaya, Can\":mailto:can@firma.com.tr\r
DESCRIPTION;LANGUAGE=tr-TR:Gündem:\\n1) Bütçe\\, 2) Plan\r
RRULE:FREQ=WEEKLY;UNTIL=20261229T060000Z;INTERVAL=1;BYDAY=TU;WKST=MO\r
EXDATE;TZID=Turkey Standard Time:20261215T090000\r
UID:040000008200E00074C5B7101A82E008000000001\r
SUMMARY;LANGUAGE=tr-TR:Haftalık toplantı\r
DTSTART;TZID=Turkey Standard Time:20261201T090000\r
DTEND;TZID=Turkey Standard Time:20261201T100000\r
CLASS:PUBLIC\r
PRIORITY:5\r
DTSTAMP:20261130T080000Z\r
TRANSP:OPAQUE\r
STATUS:CONFIRMED\r
SEQUENCE:2\r
LOCATION;LANGUAGE=tr-TR:Toplantı Odası 3\r
X-MICROSOFT-CDO-BUSYSTATUS:TENTATIVE\r
X-MICROSOFT-SKYPETEAMSMEETINGURL:https://teams.example/l/meetup\r
CATEGORIES:Proje,Müşteri\\, A\r
BEGIN:VALARM\r
ACTION:DISPLAY\r
TRIGGER;RELATED=START:-PT15M\r
END:VALARM\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:040000008200E00074C5B7101A82E008000000001\r
RECURRENCE-ID;TZID=Turkey Standard Time:20261208T090000\r
DTSTART;TZID=Ozel Bolge:20261208T110000\r
DURATION:PT2H\r
SUMMARY:Ertelenen toplantı\r
END:VEVENT\r
BEGIN:VEVENT\r
SUMMARY:UID'siz bozuk\r
DTSTART:20261201T090000Z\r
END:VEVENT\r
BEGIN:X-UNKNOWN\r
FOO:bar\r
END:X-UNKNOWN\r
END:VCALENDAR\r
";

#[test]
fn parses_outlook_invite_with_exception_and_alarm() {
    let cal = parse_calendar(OUTLOOK_INVITE, ParseOptions::default()).unwrap();
    assert_eq!(cal.method, Some(Method::Request));
    assert_eq!(cal.events.len(), 2, "{:?}", cal.warnings);
    assert!(cal.warnings.iter().any(|w| w.contains("UID yok")));

    let master = &cal.events[0];
    assert_eq!(master.summary, "Haftalık toplantı");
    assert_eq!(master.description.as_deref(), Some("Gündem:\n1) Bütçe, 2) Plan"));
    // 09:00 İstanbul (UTC+3) = 06:00Z.
    assert_eq!(master.start.to_utc_ms(Tz::UTC), 1_796_104_800_000);
    assert_eq!(event_end_ms(master, Tz::UTC) - master.start.to_utc_ms(Tz::UTC), 3_600_000);
    assert_eq!(master.show_as, ShowAs::Tentative);
    assert_eq!(master.sequence, 2);
    assert_eq!(master.organizer.as_ref().map(|o| o.address.as_str()), Some("ayse@firma.com.tr"));
    assert_eq!(master.attendees.len(), 2);
    assert_eq!(master.attendees[0].address, "ben@ornek.com");
    assert!(master.attendees[0].rsvp);
    assert_eq!(master.attendees[1].name.as_deref(), Some("Kaya, Can"));
    assert_eq!(master.attendees[1].role, AttendeeRole::Optional);
    assert_eq!(master.exdates.len(), 1);
    assert_eq!(master.meeting_url.as_deref(), Some("https://teams.example/l/meetup"));
    assert_eq!(master.categories, vec!["Proje", "Müşteri, A"]);
    assert_eq!(master.alarms_minutes_before, vec![15]);

    let exception = &cal.events[1];
    assert!(exception.recurrence_id.is_some());
    // "Ozel Bolge" tanınmaz → VTIMEZONE'dan +04:00 (Etc/GMT-4).
    // 11:00 (+04) = 07:00Z.
    assert_eq!(exception.start.to_utc_ms(Tz::UTC), 1_796_104_800_000 + 7 * 86_400_000 + 3_600_000);
    assert_eq!(event_end_ms(exception, Tz::UTC) - exception.start.to_utc_ms(Tz::UTC), 2 * 3_600_000);
}

#[test]
fn parses_todo_and_freebusy() {
    let text = "BEGIN:VCALENDAR\nBEGIN:VTODO\nUID:t1\nSUMMARY:Rapor\nDUE;VALUE=DATE:20261220\nPRIORITY:1\nSTATUS:IN-PROCESS\nRELATED-TO:t0\nEND:VTODO\nBEGIN:VFREEBUSY\nATTENDEE:mailto:x@y.z\nDTSTART:20261201T000000Z\nDTEND:20261202T000000Z\nFREEBUSY;FBTYPE=BUSY:20261201T090000Z/PT1H,20261201T130000Z/20261201T140000Z\nFREEBUSY;FBTYPE=FREE:20261201T150000Z/PT1H\nEND:VFREEBUSY\nEND:VCALENDAR\n";
    let cal = parse_calendar(text, ParseOptions::default()).unwrap();
    let todo = &cal.todos[0];
    assert_eq!(todo.priority, TaskPriority::High);
    assert_eq!(todo.status, TaskStatus::InProgress);
    assert!(todo.due.unwrap().is_date());
    assert_eq!(todo.parent_uid.as_deref(), Some("t0"));
    let fb = &cal.freebusy[0];
    assert_eq!(fb.attendee.as_deref(), Some("x@y.z"));
    assert_eq!(fb.busy.len(), 2);
    assert_eq!(fb.busy[0].end - fb.busy[0].start, 3_600_000);
}

#[test]
fn rejects_structural_garbage() {
    assert!(parse_calendar("BEGIN:VEVENT\nEND:VEVENT\n", ParseOptions::default()).is_err());
    assert!(parse_calendar("BEGIN:VCALENDAR\nBEGIN:VEVENT\nEND:VCALENDAR\n", ParseOptions::default()).is_err());
    assert!(parse_calendar("BEGIN:VCALENDAR\nBEGIN:VEVENT\n", ParseOptions::default()).is_err());
    let many = format!("BEGIN:VCALENDAR\n{}END:VCALENDAR\n", "BEGIN:VEVENT\nUID:a\nDTSTART:20260101T000000Z\nEND:VEVENT\n".repeat(3));
    assert!(parse_calendar(&many, ParseOptions { max_components: 2, ..ParseOptions::default() }).is_err());
}
