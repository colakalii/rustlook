//! iCalendar tarih/saat, süre ve `VTIMEZONE` üretimi.

use crate::contentline::{ContentLine, LineWriter};
use crate::timezone::{local_to_utc, resolve_tzid, utc_ms_to_local};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Offset, TimeZone, Utc};
use chrono_tz::Tz;
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashMap;

/// iCalendar zaman değeri (RFC 5545 §3.3.4–3.3.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IcalTime {
    /// `...Z` biçimi (UTC ms).
    Utc(i64),
    /// `TZID` parametreli yerel saat.
    Zoned {
        /// Duvar saati.
        local: NaiveDateTime,
        /// Dilim.
        tz: Tz,
    },
    /// Dilimsiz (yüzen) saat: takvimin diliminde yorumlanır.
    Floating(NaiveDateTime),
    /// `VALUE=DATE` (tüm gün).
    Date(NaiveDate),
}

impl IcalTime {
    /// UTC milisaniye; yüzen saatler `default_tz`'de, tarihler UTC gece yarısında.
    #[must_use]
    pub fn to_utc_ms(self, default_tz: Tz) -> i64 {
        match self {
            Self::Utc(ms) => ms,
            Self::Zoned { local, tz } => local_to_utc(local, tz).timestamp_millis(),
            Self::Floating(local) => local_to_utc(local, default_tz).timestamp_millis(),
            Self::Date(date) => date.and_hms_opt(0, 0, 0).map_or(0, |d| Utc.from_utc_datetime(&d).timestamp_millis()),
        }
    }

    /// Bu değerin saklanacağı dilim adı (`UTC` veya IANA adı).
    #[must_use]
    pub fn tz_name(self, default_tz: Tz) -> String {
        match self {
            Self::Utc(_) | Self::Date(_) => "UTC".to_owned(),
            Self::Zoned { tz, .. } => tz.name().to_owned(),
            Self::Floating(_) => default_tz.name().to_owned(),
        }
    }

    /// Tüm gün mü.
    #[must_use]
    pub const fn is_date(self) -> bool {
        matches!(self, Self::Date(_))
    }
}

/// Belgedeki `VTIMEZONE` tanımlarından çıkarılan yedek eşleme: tanınmayan
/// `TZID` → standart UTC farkına denk `Etc/GMT±N`.
pub type TzFallbacks = HashMap<String, Tz>;

/// `TZID` değerini çözer: IANA/Windows/önekli ad, yoksa belgedeki `VTIMEZONE`.
pub(crate) fn tz_for(tzid: &str, fallbacks: &TzFallbacks, warnings: &mut Vec<String>) -> Tz {
    if let Some(tz) = resolve_tzid(tzid) {
        return tz;
    }
    if let Some(tz) = fallbacks.get(tzid) {
        return *tz;
    }
    warnings.push(format!("tanınmayan saat dilimi '{tzid}', UTC varsayıldı"));
    Tz::UTC
}

fn invalid(message: impl Into<String>) -> DomainError {
    DomainError::Validation(message.into())
}

fn parse_date(value: &str) -> DomainResult<NaiveDate> {
    NaiveDate::parse_from_str(value.get(..8).unwrap_or(value), "%Y%m%d").map_err(|_| invalid(format!("geçersiz tarih: {value}")))
}

fn parse_local(value: &str) -> DomainResult<NaiveDateTime> {
    NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").map_err(|_| invalid(format!("geçersiz tarih-saat: {value}")))
}

/// Tek tarih/saat değeri (`TZID`, `VALUE=DATE`, `Z`).
///
/// # Errors
/// Biçim bozuksa.
pub fn parse_time_value(
    value: &str,
    tzid: Option<&str>,
    is_date: bool,
    fallbacks: &TzFallbacks,
    warnings: &mut Vec<String>,
) -> DomainResult<IcalTime> {
    let value = value.trim();
    if is_date || (value.len() == 8 && !value.contains('T')) {
        return parse_date(value).map(IcalTime::Date);
    }
    if let Some(utc) = value.strip_suffix('Z').or_else(|| value.strip_suffix('z')) {
        let local = parse_local(utc)?;
        return Ok(IcalTime::Utc(Utc.from_utc_datetime(&local).timestamp_millis()));
    }
    let local = parse_local(value)?;
    Ok(match tzid {
        Some(tzid) => IcalTime::Zoned { local, tz: tz_for(tzid, fallbacks, warnings) },
        None => IcalTime::Floating(local),
    })
}

/// Satırın zaman değeri.
///
/// # Errors
/// Biçim bozuksa.
pub fn parse_time(line: &ContentLine, fallbacks: &TzFallbacks, warnings: &mut Vec<String>) -> DomainResult<IcalTime> {
    let is_date = line.param("VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE"));
    parse_time_value(&line.value, line.param("TZID"), is_date, fallbacks, warnings)
}

/// Virgüllü zaman listesi (`EXDATE`, `RDATE`); `PERIOD` değerlerinde başlangıç alınır.
///
/// # Errors
/// Bir öğe bozuksa.
pub fn parse_time_list(line: &ContentLine, fallbacks: &TzFallbacks, warnings: &mut Vec<String>) -> DomainResult<Vec<IcalTime>> {
    let is_date = line.param("VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE"));
    line.value
        .split(',')
        .filter(|v| !v.trim().is_empty())
        .map(|v| {
            let start = v.split('/').next().unwrap_or(v);
            parse_time_value(start, line.param("TZID"), is_date, fallbacks, warnings)
        })
        .collect()
}

/// ISO 8601 süre (`P1D`, `PT1H30M`, `-PT15M`, `P2W`).
///
/// # Errors
/// Biçim bozuksa.
pub fn parse_duration(value: &str) -> DomainResult<Duration> {
    let value = value.trim();
    let (negative, rest) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value.strip_prefix('+').unwrap_or(value)),
    };
    let rest = rest.strip_prefix('P').ok_or_else(|| invalid(format!("geçersiz süre: {value}")))?;
    let mut total = Duration::zero();
    let mut number = String::new();
    let mut in_time = false;
    for c in rest.chars() {
        match c {
            '0'..='9' => number.push(c),
            'T' => in_time = true,
            unit => {
                let n: i64 = number.parse().map_err(|_| invalid(format!("geçersiz süre: {value}")))?;
                number.clear();
                total += match (unit, in_time) {
                    ('W', false) => Duration::weeks(n),
                    ('D', false) => Duration::days(n),
                    ('H', true) => Duration::hours(n),
                    ('M', true) => Duration::minutes(n),
                    ('S', true) => Duration::seconds(n),
                    _ => return Err(invalid(format!("geçersiz süre: {value}"))),
                };
            }
        }
    }
    if !number.is_empty() {
        return Err(invalid(format!("geçersiz süre: {value}")));
    }
    Ok(if negative { -total } else { total })
}

/// Süreyi ISO 8601 olarak yazar.
#[must_use]
pub fn format_duration(duration: Duration) -> String {
    let negative = duration < Duration::zero();
    let mut seconds = duration.num_seconds().abs();
    let days = seconds / 86_400;
    seconds %= 86_400;
    let (hours, minutes, secs) = (seconds / 3600, (seconds % 3600) / 60, seconds % 60);
    let mut out = String::from(if negative { "-P" } else { "P" });
    if days > 0 {
        out.push_str(&format!("{days}D"));
    }
    if hours > 0 || minutes > 0 || secs > 0 || days == 0 {
        out.push('T');
        if hours > 0 {
            out.push_str(&format!("{hours}H"));
        }
        if minutes > 0 {
            out.push_str(&format!("{minutes}M"));
        }
        if secs > 0 || (hours == 0 && minutes == 0) {
            out.push_str(&format!("{secs}S"));
        }
    }
    out
}

/// UTC milisaniyeyi `YYYYMMDDTHHMMSSZ` olarak yazar.
#[must_use]
pub fn format_utc(ms: i64) -> String {
    chrono::DateTime::<Utc>::from_timestamp_millis(ms).map_or_else(String::new, |d| d.format("%Y%m%dT%H%M%SZ").to_string())
}

/// UTC milisaniyenin tarih kısmı (`YYYYMMDD`).
#[must_use]
pub fn format_date(ms: i64) -> String {
    chrono::DateTime::<Utc>::from_timestamp_millis(ms).map_or_else(String::new, |d| d.format("%Y%m%d").to_string())
}

/// `AD;TZID=..:yerel` veya `AD:...Z` satırı.
#[must_use]
pub fn time_property(name: &str, ms: i64, tz_name: &str, all_day: bool) -> String {
    if all_day {
        return format!("{name};VALUE=DATE:{}", format_date(ms));
    }
    match tz_name.parse::<Tz>() {
        Ok(tz) if tz != Tz::UTC && tz_name != "UTC" => match utc_ms_to_local(ms, tz) {
            Some(local) => format!("{name};TZID={}:{}", tz.name(), local.format("%Y%m%dT%H%M%S")),
            None => format!("{name}:{}", format_utc(ms)),
        },
        _ => format!("{name}:{}", format_utc(ms)),
    }
}

/// `VTIMEZONE` bileşeni: `year` yılındaki geçişlerden STANDARD/DAYLIGHT
/// kuralları (ayın n'inci veya son pazarı) üretir. Yaz saati yoksa yalnız
/// STANDARD yazılır. Tüm `TZID` başvurularının tanımını içermek RFC 5545 gereğidir.
pub fn write_vtimezone(out: &mut LineWriter, tz: Tz, year: i32) {
    out.raw("BEGIN:VTIMEZONE");
    out.raw(&format!("TZID:{}", tz.name()));
    let Some(start) = NaiveDate::from_ymd_opt(year, 1, 1).and_then(|d| d.and_hms_opt(0, 0, 0)) else {
        out.raw("END:VTIMEZONE");
        return;
    };
    let offset_at = |t: NaiveDateTime| tz.offset_from_utc_datetime(&t).fix().local_minus_utc();
    let mut transitions = Vec::new();
    let mut previous = offset_at(start);
    for hour in 1..(366 * 24) {
        let t = start + Duration::hours(hour);
        let current = offset_at(t);
        if current != previous {
            transitions.push((t, previous, current));
            previous = current;
        }
    }
    let fmt_offset = |seconds: i32| {
        let sign = if seconds < 0 { '-' } else { '+' };
        let abs = seconds.abs();
        format!("{sign}{:02}{:02}", abs / 3600, (abs % 3600) / 60)
    };
    if transitions.is_empty() {
        let offset = fmt_offset(previous);
        out.raw("BEGIN:STANDARD");
        out.raw("DTSTART:19700101T000000");
        out.raw(&format!("TZOFFSETFROM:{offset}"));
        out.raw(&format!("TZOFFSETTO:{offset}"));
        out.raw("END:STANDARD");
    }
    for (utc, from, to) in transitions.into_iter().take(2) {
        let local = utc + Duration::seconds(i64::from(from));
        let kind = if to > from { "DAYLIGHT" } else { "STANDARD" };
        let day = local.day();
        let days_in_month = NaiveDate::from_ymd_opt(local.year(), local.month(), 1)
            .and_then(|d| d.checked_add_months(chrono::Months::new(1)))
            .map_or(31, |next| next.pred_opt().map_or(31, |last| last.day()));
        let ordinal = if day + 7 > days_in_month { -1 } else { i64::from((day - 1) / 7 + 1) };
        let weekday = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"]
            .get(local.weekday().num_days_from_monday() as usize)
            .copied()
            .unwrap_or("SU");
        out.raw(&format!("BEGIN:{kind}"));
        out.raw(&format!("DTSTART:{}", local.format("%Y%m%dT%H%M%S")));
        out.raw(&format!("RRULE:FREQ=YEARLY;BYMONTH={};BYDAY={ordinal}{weekday}", local.month()));
        out.raw(&format!("TZOFFSETFROM:{}", fmt_offset(from)));
        out.raw(&format!("TZOFFSETTO:{}", fmt_offset(to)));
        out.raw(&format!("END:{kind}"));
    }
    out.raw("END:VTIMEZONE");
}

/// Standart UTC farkını (saniye) tam saatse `Etc/GMT±N` dilimine çevirir.
#[must_use]
pub fn etc_zone_for_offset(seconds: i32) -> Option<Tz> {
    if seconds % 3600 != 0 {
        return None;
    }
    let hours = seconds / 3600;
    // Etc/GMT işaretleri terstir: UTC+3 = Etc/GMT-3.
    let name = match hours {
        0 => "Etc/UTC".to_owned(),
        h if h > 0 => format!("Etc/GMT-{h}"),
        h => format!("Etc/GMT+{}", -h),
    };
    name.parse().ok()
}

/// `TZOFFSETTO` değerini (`+0300`) saniyeye çevirir.
#[must_use]
pub fn parse_offset(value: &str) -> Option<i32> {
    let value = value.trim();
    let (sign, rest) = match value.chars().next()? {
        '+' => (1, value.get(1..)?),
        '-' => (-1, value.get(1..)?),
        _ => (1, value),
    };
    let hours: i32 = rest.get(..2)?.parse().ok()?;
    let minutes: i32 = rest.get(2..4)?.parse().ok()?;
    let seconds: i32 = rest.get(4..6).and_then(|s| s.parse().ok()).unwrap_or(0);
    Some(sign * (hours * 3600 + minutes * 60 + seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_parse_and_format() {
        assert_eq!(parse_duration("PT1H30M").unwrap(), Duration::minutes(90));
        assert_eq!(parse_duration("-PT15M").unwrap(), Duration::minutes(-15));
        assert_eq!(parse_duration("P1W").unwrap(), Duration::days(7));
        assert_eq!(parse_duration("P1DT2H").unwrap(), Duration::hours(26));
        assert!(parse_duration("1H").is_err());
        assert!(parse_duration("PT5").is_err());
        assert_eq!(format_duration(Duration::minutes(-15)), "-PT15M");
        assert_eq!(format_duration(Duration::hours(26)), "P1DT2H");
        assert_eq!(format_duration(Duration::zero()), "PT0S");
    }

    #[test]
    fn times_parse_in_all_forms() {
        let fb = TzFallbacks::new();
        let mut w = Vec::new();
        assert_eq!(parse_time_value("20261201T090000Z", None, false, &fb, &mut w).unwrap(), IcalTime::Utc(1_796_115_600_000));
        let zoned = parse_time_value("20261201T120000", Some("Turkey Standard Time"), false, &fb, &mut w).unwrap();
        assert_eq!(zoned.to_utc_ms(Tz::UTC), 1_796_115_600_000);
        assert!(parse_time_value("20261201", None, false, &fb, &mut w).unwrap().is_date());
        let floating = parse_time_value("20261201T120000", None, false, &fb, &mut w).unwrap();
        assert_eq!(floating.to_utc_ms(Tz::Europe__Istanbul), 1_796_115_600_000);
        assert!(w.is_empty());
        let _ = parse_time_value("20261201T120000", Some("Bilinmez"), false, &fb, &mut w).unwrap();
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn vtimezone_has_eu_rules() {
        let mut out = LineWriter::new();
        write_vtimezone(&mut out, Tz::Europe__Berlin, 2026);
        let text = out.finish();
        assert!(text.contains("BEGIN:DAYLIGHT"), "{text}");
        assert!(text.contains("RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU"), "{text}");
        assert!(text.contains("RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU"), "{text}");
        assert!(text.contains("TZOFFSETTO:+0200"));
        let mut out = LineWriter::new();
        write_vtimezone(&mut out, Tz::Europe__Istanbul, 2026);
        assert!(out.finish().contains("TZOFFSETTO:+0300"));
        assert_eq!(etc_zone_for_offset(3 * 3600), Some(Tz::Etc__GMTMinus3));
        assert_eq!(parse_offset("-0530"), Some(-(5 * 3600 + 30 * 60)));
    }
}
