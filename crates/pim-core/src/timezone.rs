//! Saat dilimi çözümleme ve yerel ↔ UTC dönüşümü (`chrono-tz`, tam IANA veritabanı).
//!
//! Outlook ve Exchange davetlerinde `TZID` çoğu zaman Windows adıdır
//! (`Turkey Standard Time`); Thunderbird gibi istemciler önek ekler
//! (`/mozilla.org/20050126_1/Europe/Istanbul`). [`resolve_tzid`] bunları IANA
//! adına çevirir. Yaz saati geçişinde olmayan yerel saatler (ileri sarma
//! boşluğu) geçişten önceki UTC farkıyla yorumlanır; iki kez yaşanan saatlerde
//! (geri sarma) ilki seçilir (RFC 5545 §3.3.5).

use chrono::{DateTime, Duration, LocalResult, NaiveDateTime, Offset, TimeZone, Utc};
use chrono_tz::Tz;

/// Windows saat dilimi adı → IANA (CLDR `windowsZones.xml`, "001" bölgesi).
const WINDOWS_ZONES: &[(&str, &str)] = &[
    ("Dateline Standard Time", "Etc/GMT+12"),
    ("UTC-11", "Etc/GMT+11"),
    ("Hawaiian Standard Time", "Pacific/Honolulu"),
    ("Alaskan Standard Time", "America/Anchorage"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("Pacific Standard Time (Mexico)", "America/Tijuana"),
    ("US Mountain Standard Time", "America/Phoenix"),
    ("Mountain Standard Time", "America/Denver"),
    ("Central America Standard Time", "America/Guatemala"),
    ("Central Standard Time", "America/Chicago"),
    ("Central Standard Time (Mexico)", "America/Mexico_City"),
    ("Canada Central Standard Time", "America/Regina"),
    ("SA Pacific Standard Time", "America/Bogota"),
    ("Eastern Standard Time", "America/New_York"),
    ("US Eastern Standard Time", "America/Indianapolis"),
    ("Venezuela Standard Time", "America/Caracas"),
    ("Atlantic Standard Time", "America/Halifax"),
    ("SA Western Standard Time", "America/La_Paz"),
    ("Central Brazilian Standard Time", "America/Cuiaba"),
    ("Pacific SA Standard Time", "America/Santiago"),
    ("Newfoundland Standard Time", "America/St_Johns"),
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("Argentina Standard Time", "America/Buenos_Aires"),
    ("SA Eastern Standard Time", "America/Cayenne"),
    ("Greenland Standard Time", "America/Godthab"),
    ("UTC-02", "Etc/GMT+2"),
    ("Azores Standard Time", "Atlantic/Azores"),
    ("Cape Verde Standard Time", "Atlantic/Cape_Verde"),
    ("UTC", "Etc/UTC"),
    ("Coordinated Universal Time", "Etc/UTC"),
    ("GMT Standard Time", "Europe/London"),
    ("Greenwich Standard Time", "Atlantic/Reykjavik"),
    ("Morocco Standard Time", "Africa/Casablanca"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("Romance Standard Time", "Europe/Paris"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("W. Central Africa Standard Time", "Africa/Lagos"),
    ("GTB Standard Time", "Europe/Bucharest"),
    ("E. Europe Standard Time", "Europe/Chisinau"),
    ("Egypt Standard Time", "Africa/Cairo"),
    ("FLE Standard Time", "Europe/Kiev"),
    ("Israel Standard Time", "Asia/Jerusalem"),
    ("South Africa Standard Time", "Africa/Johannesburg"),
    ("Jordan Standard Time", "Asia/Amman"),
    ("Middle East Standard Time", "Asia/Beirut"),
    ("Syria Standard Time", "Asia/Damascus"),
    ("Turkey Standard Time", "Europe/Istanbul"),
    ("Arabic Standard Time", "Asia/Baghdad"),
    ("Arab Standard Time", "Asia/Riyadh"),
    ("Belarus Standard Time", "Europe/Minsk"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("E. Africa Standard Time", "Africa/Nairobi"),
    ("Iran Standard Time", "Asia/Tehran"),
    ("Arabian Standard Time", "Asia/Dubai"),
    ("Azerbaijan Standard Time", "Asia/Baku"),
    ("Caucasus Standard Time", "Asia/Yerevan"),
    ("Georgian Standard Time", "Asia/Tbilisi"),
    ("Afghanistan Standard Time", "Asia/Kabul"),
    ("West Asia Standard Time", "Asia/Tashkent"),
    ("Pakistan Standard Time", "Asia/Karachi"),
    ("India Standard Time", "Asia/Calcutta"),
    ("Sri Lanka Standard Time", "Asia/Colombo"),
    ("Nepal Standard Time", "Asia/Katmandu"),
    ("Central Asia Standard Time", "Asia/Almaty"),
    ("Bangladesh Standard Time", "Asia/Dhaka"),
    ("Myanmar Standard Time", "Asia/Rangoon"),
    ("SE Asia Standard Time", "Asia/Bangkok"),
    ("China Standard Time", "Asia/Shanghai"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("Taipei Standard Time", "Asia/Taipei"),
    ("W. Australia Standard Time", "Australia/Perth"),
    ("Korea Standard Time", "Asia/Seoul"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("Cen. Australia Standard Time", "Australia/Adelaide"),
    ("AUS Central Standard Time", "Australia/Darwin"),
    ("E. Australia Standard Time", "Australia/Brisbane"),
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("Tasmania Standard Time", "Australia/Hobart"),
    ("Vladivostok Standard Time", "Asia/Vladivostok"),
    ("New Zealand Standard Time", "Pacific/Auckland"),
    ("Fiji Standard Time", "Pacific/Fiji"),
    ("Tonga Standard Time", "Pacific/Tongatapu"),
];

/// `TZID` değerini IANA saat dilimine çevirir: IANA adı, Windows adı veya
/// önekli IANA yolu (`/.../Europe/Istanbul`). Tanınmazsa `None`.
#[must_use]
pub fn resolve_tzid(tzid: &str) -> Option<Tz> {
    let tzid = tzid.trim().trim_matches('"');
    if tzid.is_empty() {
        return None;
    }
    if let Ok(tz) = tzid.parse::<Tz>() {
        return Some(tz);
    }
    if let Some((_, iana)) = WINDOWS_ZONES.iter().find(|(windows, _)| windows.eq_ignore_ascii_case(tzid)) {
        return iana.parse().ok();
    }
    // Önekli yol: sondan iki/üç bileşeni dene ("America/Argentina/Buenos_Aires").
    let parts: Vec<&str> = tzid.split('/').filter(|p| !p.is_empty()).collect();
    for take in [3, 2, 1] {
        if parts.len() >= take {
            let candidate = parts.get(parts.len() - take..).unwrap_or_default().join("/");
            if let Ok(tz) = candidate.parse::<Tz>() {
                return Some(tz);
            }
        }
    }
    None
}

/// Yerel duvar saatini UTC'ye çevirir (boşlukta önceki farkı, çakışmada ilkini kullanır).
#[must_use]
pub fn local_to_utc(local: NaiveDateTime, tz: Tz) -> DateTime<Utc> {
    match tz.from_local_datetime(&local) {
        LocalResult::Single(dt) => dt.with_timezone(&Utc),
        LocalResult::Ambiguous(first, _) => first.with_timezone(&Utc),
        LocalResult::None => {
            // Boşluk: geçişten önceki UTC farkıyla yorumla (RFC 5545 §3.3.5);
            // 02:30 (CET→CEST boşluğu) = 01:30 UTC = 03:30 CEST.
            let before = (1..=6).find_map(|hours| match tz.from_local_datetime(&(local - Duration::hours(hours))) {
                LocalResult::Single(dt) | LocalResult::Ambiguous(_, dt) => Some(dt.offset().fix()),
                LocalResult::None => None,
            });
            match before {
                Some(offset) => Utc.from_utc_datetime(&(local - Duration::seconds(i64::from(offset.local_minus_utc())))),
                None => Utc.from_utc_datetime(&local),
            }
        }
    }
}

/// UTC milisaniyeyi verilen dilimde tarih-saate çevirir.
#[must_use]
pub fn utc_ms_to_local(ms: i64, tz: Tz) -> Option<DateTime<Tz>> {
    DateTime::<Utc>::from_timestamp_millis(ms).map(|dt| dt.with_timezone(&tz))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    #[test]
    fn resolves_iana_windows_and_prefixed() {
        assert_eq!(resolve_tzid("Europe/Istanbul"), Some(Tz::Europe__Istanbul));
        assert_eq!(resolve_tzid("Turkey Standard Time"), Some(Tz::Europe__Istanbul));
        assert_eq!(resolve_tzid("w. europe standard time"), Some(Tz::Europe__Berlin));
        assert_eq!(resolve_tzid("/mozilla.org/20050126_1/America/Argentina/Buenos_Aires"), Some(Tz::America__Argentina__Buenos_Aires));
        assert_eq!(resolve_tzid("Mars/Olympus"), None);
        assert_eq!(resolve_tzid(""), None);
    }

    #[test]
    fn dst_gap_moves_forward_and_overlap_takes_first() {
        let berlin = Tz::Europe__Berlin;
        // 2026-03-29 02:30 Berlin'de yok (02:00 → 03:00).
        let gap = NaiveDate::from_ymd_opt(2026, 3, 29).unwrap().and_hms_opt(2, 30, 0).unwrap();
        assert_eq!(local_to_utc(gap, berlin).to_rfc3339(), "2026-03-29T01:30:00+00:00");
        // 2026-10-25 02:30 iki kez yaşanır; ilki (CEST, UTC+2).
        let overlap = NaiveDate::from_ymd_opt(2026, 10, 25).unwrap().and_hms_opt(2, 30, 0).unwrap();
        assert_eq!(local_to_utc(overlap, berlin).to_rfc3339(), "2026-10-25T00:30:00+00:00");
    }
}
