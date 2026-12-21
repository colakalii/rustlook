//! Tarih, süre ve boyut değerlerinin ayrıştırılması.

use super::QueryContext;
use chrono::{Datelike, Duration, FixedOffset, NaiveDate, TimeZone};

/// Takvim aralığı: yerel saat diliminde `[başlangıç, bitiş)` (epoch ms).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) start: i64,
    pub(crate) end: i64,
}

/// `2026-12-14`, `2026-12`, `2026`, `14.12.2026`, `12.2026`, `2026/12/14`,
/// `today|bugün`, `yesterday|dün` → yerel gün/ay/yıl aralığı.
pub(crate) fn parse_span(value: &str, ctx: &QueryContext) -> Option<Span> {
    let offset = FixedOffset::east_opt(ctx.utc_offset_minutes.checked_mul(60)?)?;
    let today = offset.timestamp_millis_opt(ctx.now_ms).single()?.date_naive();
    let lower = value.trim().to_lowercase();
    let (start, end) = match lower.as_str() {
        "today" | "bugün" | "bugun" => (today, today.succ_opt()?),
        "yesterday" | "dün" | "dun" => (today.pred_opt()?, today),
        _ => calendar_span(&lower.replace('/', "-"))?,
    };
    Some(Span { start: local_midnight(start, offset)?, end: local_midnight(end, offset)? })
}

fn calendar_span(value: &str) -> Option<(NaiveDate, NaiveDate)> {
    let numbers: Vec<&str> = value.split(['-', '.']).collect();
    let dotted = value.contains('.');
    let num = |s: &str| s.parse::<u32>().ok();
    match numbers.as_slice() {
        [y] if y.len() == 4 => {
            let year = i32::try_from(num(y)?).ok()?;
            Some((NaiveDate::from_ymd_opt(year, 1, 1)?, NaiveDate::from_ymd_opt(year.checked_add(1)?, 1, 1)?))
        }
        [a, b] => {
            let (year, month) = if dotted { (b, a) } else { (a, b) };
            let start = NaiveDate::from_ymd_opt(i32::try_from(num(year)?).ok()?, num(month)?, 1)?;
            Some((start, next_month(start)?))
        }
        [a, b, c] => {
            let (year, month, day) = if dotted { (c, b, a) } else { (a, b, c) };
            let date = NaiveDate::from_ymd_opt(i32::try_from(num(year)?).ok()?, num(month)?, num(day)?)?;
            Some((date, date.succ_opt()?))
        }
        _ => None,
    }
}

fn next_month(date: NaiveDate) -> Option<NaiveDate> {
    if date.month() == 12 {
        NaiveDate::from_ymd_opt(date.year().checked_add(1)?, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(date.year(), date.month().checked_add(1)?, 1)
    }
}

fn local_midnight(date: NaiveDate, offset: FixedOffset) -> Option<i64> {
    let naive = date.and_hms_opt(0, 0, 0)?;
    Some(offset.from_local_datetime(&naive).single()?.timestamp_millis())
}

/// `7d`, `2w`, `3m`, `1y` (Türkçe: `7g`, `2h`, `3a`, `1y`) → süre. Ay 30, yıl 365 gün.
pub(crate) fn parse_duration(value: &str) -> Option<Duration> {
    let lower = value.trim().to_lowercase();
    let split = lower.find(|c: char| !c.is_ascii_digit())?;
    let (number, unit) = lower.split_at(split);
    let n: i64 = number.parse().ok()?;
    let days = match unit {
        "d" | "g" | "gün" | "gun" => n,
        "w" | "h" | "hafta" => n.checked_mul(7)?,
        "m" | "a" | "ay" => n.checked_mul(30)?,
        "y" | "yıl" | "yil" => n.checked_mul(365)?,
        _ => return None,
    };
    Duration::try_days(days)
}

/// `"10mb"`, `"500k"`, `"1024"` → bayt (1 KB = 1024 bayt).
pub(crate) fn parse_size(value: &str) -> Option<u64> {
    let trimmed = value.trim().to_ascii_lowercase();
    let digits_end = trimmed.find(|c: char| !c.is_ascii_digit()).unwrap_or(trimmed.len());
    let (number, unit) = trimmed.split_at(digits_end);
    let number: u64 = number.parse().ok()?;
    let multiplier: u64 = match unit.trim() {
        "" | "b" => 1,
        "k" | "kb" => 1024,
        "m" | "mb" => 1024 * 1024,
        "g" | "gb" => 1024 * 1024 * 1024,
        _ => return None,
    };
    number.checked_mul(multiplier)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-14T12:00:00Z, İstanbul (UTC+3).
    const CTX: QueryContext = QueryContext { now_ms: 1_797_249_600_000, utc_offset_minutes: 180 };

    fn ms(y: i32, m: u32, d: u32) -> i64 {
        local_midnight(NaiveDate::from_ymd_opt(y, m, d).unwrap(), FixedOffset::east_opt(10_800).unwrap()).unwrap()
    }

    #[test]
    fn spans_in_local_time() {
        assert_eq!(parse_span("2026-12-14", &CTX), Some(Span { start: ms(2026, 12, 14), end: ms(2026, 12, 15) }));
        assert_eq!(parse_span("14.12.2026", &CTX), parse_span("2026/12/14", &CTX));
        assert_eq!(parse_span("2026-12", &CTX), Some(Span { start: ms(2026, 12, 1), end: ms(2027, 1, 1) }));
        assert_eq!(parse_span("02.2024", &CTX), Some(Span { start: ms(2024, 2, 1), end: ms(2024, 3, 1) }));
        assert_eq!(parse_span("2025", &CTX), Some(Span { start: ms(2025, 1, 1), end: ms(2026, 1, 1) }));
        assert_eq!(parse_span("bugün", &CTX), parse_span("2026-12-14", &CTX));
        assert_eq!(parse_span("dün", &CTX), parse_span("2026-12-13", &CTX));
        assert_eq!(parse_span("2026-13-01", &CTX), None);
        assert_eq!(parse_span("yarın", &CTX), None);
        // Yerel gece yarısı UTC'de önceki günün 21:00'idir.
        assert_eq!(ms(2026, 12, 14) % 86_400_000, 21 * 3_600_000);
    }

    #[test]
    fn durations_and_sizes() {
        assert_eq!(parse_duration("7d"), Duration::try_days(7));
        assert_eq!(parse_duration("2h"), Duration::try_days(14));
        assert_eq!(parse_duration("3ay"), Duration::try_days(90));
        assert_eq!(parse_duration("x"), None);
        assert_eq!(parse_size("5MB"), Some(5 * 1024 * 1024));
        assert_eq!(parse_size("5tb"), None);
    }
}
