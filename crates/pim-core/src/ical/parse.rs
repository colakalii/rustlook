//! `.ics` ayrıştırıcı.

use super::time::{TzFallbacks, etc_zone_for_offset, parse_duration, parse_offset, parse_time, parse_time_list};
use super::{BusyPeriod, IcalTime, IcsCalendar, IcsEvent, IcsFreeBusy, IcsPerson, IcsTodo, Method};
use crate::contentline::{ContentLine, LineLimits, parse_lines};
use chrono::Duration;
use rustlook_core::model::{AttendeeRole, AttendeeStatus, EventStatus, EventVisibility, ShowAs, TaskPriority, TaskStatus};
use rustlook_core::{DomainError, DomainResult};

/// Ayrıştırma seçenekleri.
#[derive(Debug, Clone, Copy)]
pub struct ParseOptions {
    /// Satır sınırları.
    pub lines: LineLimits,
    /// En fazla bileşen (etkinlik + görev + uygunluk).
    pub max_components: usize,
    /// Bileşen başına en fazla katılımcı.
    pub max_attendees: usize,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self { lines: LineLimits::default(), max_components: 100_000, max_attendees: 2_000 }
    }
}

/// `.ics` metnini ayrıştırır.
///
/// # Errors
/// Sözdizimi bozuksa, `VCALENDAR` yoksa veya sınırlar aşılırsa
/// [`DomainError::Validation`]. Tek bir bozuk bileşen tüm dosyayı reddetmez:
/// atlanır ve uyarı olarak raporlanır.
pub fn parse_calendar(text: &str, options: ParseOptions) -> DomainResult<IcsCalendar> {
    let lines = parse_lines(text, options.lines)?;
    if !lines.iter().any(|l| l.name == "BEGIN" && l.value.trim().eq_ignore_ascii_case("VCALENDAR")) {
        return Err(DomainError::Validation("VCALENDAR bulunamadı".into()));
    }
    let fallbacks = timezone_fallbacks(&lines);
    let mut calendar = IcsCalendar::default();
    let mut stack: Vec<String> = Vec::new();
    let mut component: Vec<ContentLine> = Vec::new();
    let mut alarms: Vec<Vec<ContentLine>> = Vec::new();
    let mut components = 0_usize;

    for line in lines {
        match line.name.as_str() {
            "BEGIN" => {
                let name = line.value.trim().to_ascii_uppercase();
                if name == "VALARM" && is_item(stack.last()) {
                    alarms.push(Vec::new());
                }
                if is_item(Some(&name)) {
                    component.clear();
                    alarms.clear();
                }
                stack.push(name);
                if stack.len() > 8 {
                    return Err(DomainError::Validation("bileşenler çok derin".into()));
                }
            }
            "END" => {
                let name = line.value.trim().to_ascii_uppercase();
                if stack.last() != Some(&name) {
                    return Err(DomainError::Validation(format!("eşleşmeyen END:{name}")));
                }
                stack.pop();
                if is_item(Some(&name)) {
                    components += 1;
                    if components > options.max_components {
                        return Err(DomainError::Validation("çok fazla takvim bileşeni".into()));
                    }
                    let lines = std::mem::take(&mut component);
                    let alarm_lines = std::mem::take(&mut alarms);
                    finish_component(&name, &lines, &alarm_lines, &fallbacks, options, &mut calendar);
                }
            }
            _ => match stack.last().map(String::as_str) {
                Some("VCALENDAR") => match line.name.as_str() {
                    "METHOD" => calendar.method = Some(Method::parse(&line.value)),
                    "PRODID" => calendar.prodid = Some(line.text()),
                    _ => {}
                },
                Some("VALARM") => {
                    if let Some(alarm) = alarms.last_mut() {
                        alarm.push(line);
                    }
                }
                Some(name) if is_item(Some(&name.to_owned())) => component.push(line),
                _ => {}
            },
        }
    }
    if !stack.is_empty() {
        return Err(DomainError::Validation("kapanmamış bileşen".into()));
    }
    Ok(calendar)
}

fn is_item(name: Option<&String>) -> bool {
    matches!(name.map(String::as_str), Some("VEVENT" | "VTODO" | "VFREEBUSY"))
}

fn finish_component(
    name: &str,
    lines: &[ContentLine],
    alarms: &[Vec<ContentLine>],
    fallbacks: &TzFallbacks,
    options: ParseOptions,
    calendar: &mut IcsCalendar,
) {
    let mut warnings = Vec::new();
    let result = match name {
        "VEVENT" => parse_event(lines, alarms, fallbacks, options, &mut warnings).map(|e| calendar.events.push(e)),
        "VTODO" => parse_todo(lines, fallbacks, &mut warnings).map(|t| calendar.todos.push(t)),
        _ => parse_freebusy(lines, fallbacks, &mut warnings).map(|f| calendar.freebusy.push(f)),
    };
    calendar.warnings.extend(warnings);
    if let Err(e) = result {
        calendar.warnings.push(format!("{name} atlandı: {e}"));
    }
}

/// Belgedeki VTIMEZONE'lardan tanınmayan TZID'ler için sabit farklı yedek.
fn timezone_fallbacks(lines: &[ContentLine]) -> TzFallbacks {
    let mut map = TzFallbacks::new();
    let mut tzid: Option<String> = None;
    let mut in_standard = false;
    for line in lines {
        match (line.name.as_str(), line.value.trim().to_ascii_uppercase().as_str()) {
            ("BEGIN", "VTIMEZONE") => tzid = None,
            ("BEGIN", "STANDARD") => in_standard = true,
            ("END", "STANDARD") => in_standard = false,
            ("TZID", _) => tzid = Some(line.value.trim().to_owned()),
            ("TZOFFSETTO", _) if in_standard => {
                if let (Some(id), Some(zone)) = (tzid.as_ref(), parse_offset(&line.value).and_then(etc_zone_for_offset)) {
                    map.entry(id.clone()).or_insert(zone);
                }
            }
            _ => {}
        }
    }
    map
}

fn first<'a>(lines: &'a [ContentLine], name: &str) -> Option<&'a ContentLine> {
    lines.iter().find(|l| l.name == name)
}

fn text(lines: &[ContentLine], name: &str) -> Option<String> {
    first(lines, name).map(ContentLine::text).filter(|t| !t.trim().is_empty())
}

fn person(line: &ContentLine) -> IcsPerson {
    let value = line.value.trim();
    let address = match value.get(..7) {
        Some(prefix) if prefix.eq_ignore_ascii_case("mailto:") => value.get(7..).unwrap_or_default(),
        _ => value,
    };
    let role = match line.param("ROLE").map(str::to_ascii_uppercase).as_deref() {
        Some("CHAIR") => AttendeeRole::Chair,
        Some("OPT-PARTICIPANT") => AttendeeRole::Optional,
        Some("NON-PARTICIPANT") => AttendeeRole::NonParticipant,
        _ => AttendeeRole::Required,
    };
    let status = match line.param("PARTSTAT").map(str::to_ascii_uppercase).as_deref() {
        Some("ACCEPTED") => AttendeeStatus::Accepted,
        Some("DECLINED") => AttendeeStatus::Declined,
        Some("TENTATIVE") => AttendeeStatus::Tentative,
        Some("DELEGATED") => AttendeeStatus::Delegated,
        _ => AttendeeStatus::NeedsAction,
    };
    IcsPerson {
        address: address.trim().to_owned(),
        name: line.param("CN").map(str::to_owned).filter(|n| !n.is_empty()),
        role,
        status,
        rsvp: line.param("RSVP").is_some_and(|v| v.eq_ignore_ascii_case("TRUE")),
    }
}

fn categories(lines: &[ContentLine]) -> Vec<String> {
    lines
        .iter()
        .filter(|l| l.name == "CATEGORIES")
        .flat_map(|l| crate::contentline::split_list(&l.value))
        .filter(|c| !c.trim().is_empty())
        .collect()
}

fn sequence(lines: &[ContentLine]) -> u32 {
    first(lines, "SEQUENCE").and_then(|l| l.value.trim().parse().ok()).unwrap_or(0)
}

fn parse_event(
    lines: &[ContentLine],
    alarms: &[Vec<ContentLine>],
    fallbacks: &TzFallbacks,
    options: ParseOptions,
    warnings: &mut Vec<String>,
) -> DomainResult<IcsEvent> {
    let uid = text(lines, "UID").ok_or_else(|| DomainError::Validation("UID yok".into()))?;
    let start = first(lines, "DTSTART")
        .ok_or_else(|| DomainError::Validation(format!("{uid}: DTSTART yok")))
        .and_then(|l| parse_time(l, fallbacks, warnings))?;
    let end = first(lines, "DTEND").map(|l| parse_time(l, fallbacks, warnings)).transpose()?;
    let duration = first(lines, "DURATION").map(|l| parse_duration(&l.value)).transpose()?;
    let mut rdates = Vec::new();
    let mut exdates = Vec::new();
    for line in lines {
        match line.name.as_str() {
            "RDATE" => rdates.extend(parse_time_list(line, fallbacks, warnings)?),
            "EXDATE" => exdates.extend(parse_time_list(line, fallbacks, warnings)?),
            _ => {}
        }
    }
    let status = match first(lines, "STATUS").map(|l| l.value.trim().to_ascii_uppercase()).as_deref() {
        Some("TENTATIVE") => EventStatus::Tentative,
        Some("CANCELLED") => EventStatus::Cancelled,
        _ => EventStatus::Confirmed,
    };
    let transparent = first(lines, "TRANSP").is_some_and(|l| l.value.trim().eq_ignore_ascii_case("TRANSPARENT"));
    let show_as = match first(lines, "X-MICROSOFT-CDO-BUSYSTATUS").map(|l| l.value.trim().to_ascii_uppercase()).as_deref() {
        Some("FREE") => ShowAs::Free,
        Some("TENTATIVE") => ShowAs::Tentative,
        Some("OOF") => ShowAs::OutOfOffice,
        Some("WORKINGELSEWHERE") => ShowAs::WorkingElsewhere,
        Some("BUSY") => ShowAs::Busy,
        _ if transparent => ShowAs::Free,
        _ if status == EventStatus::Tentative => ShowAs::Tentative,
        _ => ShowAs::Busy,
    };
    let visibility = match first(lines, "CLASS").map(|l| l.value.trim().to_ascii_uppercase()).as_deref() {
        Some("PRIVATE") => EventVisibility::Private,
        Some("CONFIDENTIAL") => EventVisibility::Confidential,
        _ => EventVisibility::Public,
    };
    let attendees: Vec<IcsPerson> = lines.iter().filter(|l| l.name == "ATTENDEE").map(person).collect();
    if attendees.len() > options.max_attendees {
        return Err(DomainError::Validation(format!("{uid}: çok fazla katılımcı")));
    }
    let meeting_url = ["X-MICROSOFT-SKYPETEAMSMEETINGURL", "X-GOOGLE-CONFERENCE", "CONFERENCE", "URL"]
        .iter()
        .find_map(|name| text(lines, name))
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"));
    let mut alarms_minutes_before = Vec::new();
    for alarm in alarms {
        let Some(trigger) = first(alarm, "TRIGGER") else { continue };
        let absolute = trigger.param("VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE-TIME"));
        let related_end = trigger.param("RELATED").is_some_and(|v| v.eq_ignore_ascii_case("END"));
        if absolute || related_end {
            warnings.push(format!("{uid}: mutlak veya bitişe göre hatırlatıcı başlangıca göre yaklaşıklanmadı"));
            continue;
        }
        match parse_duration(&trigger.value) {
            Ok(d) => alarms_minutes_before.push(-d.num_minutes()),
            Err(e) => warnings.push(format!("{uid}: {e}")),
        }
    }
    Ok(IcsEvent {
        recurrence_id: first(lines, "RECURRENCE-ID").map(|l| parse_time(l, fallbacks, warnings)).transpose()?,
        summary: text(lines, "SUMMARY").unwrap_or_default(),
        description: text(lines, "DESCRIPTION"),
        location: text(lines, "LOCATION"),
        start,
        end,
        duration,
        rrule: first(lines, "RRULE").map(|l| l.value.trim().to_owned()).filter(|r| !r.is_empty()),
        rdates,
        exdates,
        status,
        show_as,
        visibility,
        organizer: first(lines, "ORGANIZER").map(person),
        attendees,
        sequence: sequence(lines),
        dtstamp: first(lines, "DTSTAMP")
            .and_then(|l| parse_time(l, fallbacks, warnings).ok())
            .map(|t| t.to_utc_ms(chrono_tz::Tz::UTC)),
        meeting_url,
        categories: categories(lines),
        alarms_minutes_before,
        uid,
    })
}

fn parse_todo(lines: &[ContentLine], fallbacks: &TzFallbacks, warnings: &mut Vec<String>) -> DomainResult<IcsTodo> {
    let uid = text(lines, "UID").ok_or_else(|| DomainError::Validation("UID yok".into()))?;
    let completed = first(lines, "COMPLETED")
        .map(|l| parse_time(l, fallbacks, warnings))
        .transpose()?
        .map(|t| t.to_utc_ms(chrono_tz::Tz::UTC));
    let status = match first(lines, "STATUS").map(|l| l.value.trim().to_ascii_uppercase()).as_deref() {
        Some("COMPLETED") => TaskStatus::Completed,
        Some("IN-PROCESS") => TaskStatus::InProgress,
        Some("CANCELLED") => TaskStatus::Deferred,
        _ if completed.is_some() => TaskStatus::Completed,
        _ => TaskStatus::NotStarted,
    };
    let priority = match first(lines, "PRIORITY").and_then(|l| l.value.trim().parse::<u8>().ok()) {
        Some(1..=4) => TaskPriority::High,
        Some(6..=9) => TaskPriority::Low,
        _ => TaskPriority::Normal,
    };
    Ok(IcsTodo {
        summary: text(lines, "SUMMARY").unwrap_or_default(),
        description: text(lines, "DESCRIPTION"),
        start: first(lines, "DTSTART").map(|l| parse_time(l, fallbacks, warnings)).transpose()?,
        due: first(lines, "DUE").map(|l| parse_time(l, fallbacks, warnings)).transpose()?,
        completed,
        status,
        priority,
        rrule: first(lines, "RRULE").map(|l| l.value.trim().to_owned()),
        parent_uid: lines
            .iter()
            .find(|l| l.name == "RELATED-TO" && l.param("RELTYPE").is_none_or(|r| r.eq_ignore_ascii_case("PARENT")))
            .map(ContentLine::text),
        categories: categories(lines),
        uid,
    })
}

fn parse_freebusy(lines: &[ContentLine], fallbacks: &TzFallbacks, warnings: &mut Vec<String>) -> DomainResult<IcsFreeBusy> {
    let utc = |name: &str, warnings: &mut Vec<String>| -> DomainResult<Option<i64>> {
        first(lines, name)
            .map(|l| parse_time(l, fallbacks, warnings).map(|t| t.to_utc_ms(chrono_tz::Tz::UTC)))
            .transpose()
    };
    let mut busy = Vec::new();
    for line in lines.iter().filter(|l| l.name == "FREEBUSY") {
        let show_as = match line.param("FBTYPE").map(str::to_ascii_uppercase).as_deref() {
            Some("FREE") => continue,
            Some("BUSY-TENTATIVE") => ShowAs::Tentative,
            Some("BUSY-UNAVAILABLE") => ShowAs::OutOfOffice,
            _ => ShowAs::Busy,
        };
        for period in line.value.split(',') {
            let Some((start, end)) = period.split_once('/') else { continue };
            let start = super::time::parse_time_value(start, None, false, fallbacks, warnings)?.to_utc_ms(chrono_tz::Tz::UTC);
            let end = if end.starts_with(['P', '+', '-']) {
                start + parse_duration(end)?.num_milliseconds()
            } else {
                super::time::parse_time_value(end, None, false, fallbacks, warnings)?.to_utc_ms(chrono_tz::Tz::UTC)
            };
            if end > start {
                busy.push(BusyPeriod { start, end, show_as });
            }
        }
    }
    Ok(IcsFreeBusy {
        attendee: first(lines, "ATTENDEE").map(|l| person(l).address),
        start: utc("DTSTART", warnings)?,
        end: utc("DTEND", warnings)?,
        busy,
    })
}

/// Etkinlik bitişi: `DTEND`, yoksa `DTSTART + DURATION`, yoksa tüm gün için
/// bir gün, diğerlerinde sıfır süre (RFC 5545 §3.6.1).
#[must_use]
pub fn event_end_ms(event: &IcsEvent, default_tz: chrono_tz::Tz) -> i64 {
    let start = event.start.to_utc_ms(default_tz);
    match (event.end, event.duration) {
        (Some(end), _) => end.to_utc_ms(default_tz).max(start),
        (None, Some(duration)) => start + duration.num_milliseconds().max(0),
        (None, None) if matches!(event.start, IcalTime::Date(_)) => start + Duration::days(1).num_milliseconds(),
        (None, None) => start,
    }
}

#[cfg(test)]
mod tests;
