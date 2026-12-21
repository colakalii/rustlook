//! Free/Busy: dolu dönemleri birleştirme, ortak boş zaman bulma ve
//! `VFREEBUSY` yayını.
//!
//! Yerel hesapların uygunluğu oluşum önbelleğinden ([`local_busy`]) gelir.
//! Uzak katılımcılar için [`FreeBusyProvider`] uygulanır (Graph
//! `getSchedule`, EWS `GetUserAvailability`; Faz 8'de bağlanır).

use crate::ical::{self, BusyPeriod, Method};
use crate::store;
use crate::timezone::local_to_utc;
use async_trait::async_trait;
use chrono::{Datelike, Duration, NaiveTime, TimeZone};
use chrono_tz::Tz;
use rustlook_core::ids::{AccountId, CalendarId};
use rustlook_core::model::ShowAs;
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashMap;
use storage_sync::Storage;

/// Bir sorguda en fazla bakılacak aralık (uygunluk ekranları için yeterli).
pub const MAX_RANGE_MS: i64 = 92 * 86_400_000;

const fn severity(show_as: ShowAs) -> u8 {
    match show_as {
        ShowAs::Free => 0,
        ShowAs::WorkingElsewhere => 1,
        ShowAs::Tentative => 2,
        ShowAs::Busy => 3,
        ShowAs::OutOfOffice => 4,
    }
}

const BY_SEVERITY: [ShowAs; 5] = [ShowAs::Free, ShowAs::WorkingElsewhere, ShowAs::Tentative, ShowAs::Busy, ShowAs::OutOfOffice];

/// Dönemleri çakışmasız, sıralı parçalara böler; çakışan parçada en güçlü
/// durum (izinli > meşgul > belirsiz > başka yerde) kazanır. Bitişik aynı
/// durumlu parçalar birleştirilir, boş dönemler atılır.
#[must_use]
pub fn merge_busy(periods: &[BusyPeriod]) -> Vec<BusyPeriod> {
    let mut edges: Vec<(i64, i32, u8)> = Vec::with_capacity(periods.len() * 2);
    for p in periods.iter().filter(|p| p.end > p.start && p.show_as != ShowAs::Free) {
        let level = severity(p.show_as);
        edges.push((p.start, 1, level));
        edges.push((p.end, -1, level));
    }
    edges.sort_unstable();
    let mut counts = [0_i32; 5];
    let mut out: Vec<BusyPeriod> = Vec::new();
    let mut cursor: Option<i64> = None;
    let mut edges = edges.into_iter().peekable();
    while let Some(&(at, _, _)) = edges.peek() {
        let current = BY_SEVERITY
            .iter()
            .zip(counts.iter())
            .rev()
            .find(|(show_as, count)| **count > 0 && **show_as != ShowAs::Free)
            .map(|(show_as, _)| *show_as);
        if let (Some(from), Some(show_as)) = (cursor, current)
            && at > from
        {
            match out.last_mut() {
                Some(last) if last.end == from && last.show_as == show_as => last.end = at,
                _ => out.push(BusyPeriod { start: from, end: at, show_as }),
            }
        }
        while let Some((_, delta, level)) = edges.next_if(|edge| edge.0 == at) {
            if let Some(count) = counts.get_mut(usize::from(level)) {
                *count += delta;
            }
        }
        cursor = Some(at);
    }
    out
}

/// Hesabın tüm takvimlerinden `[from, to)` dolu dönemleri (birleştirilmiş).
///
/// # Errors
/// Aralık geçersizse veya depolama hatası.
pub async fn local_busy(storage: &Storage, account: AccountId, from: i64, to: i64) -> DomainResult<Vec<BusyPeriod>> {
    check_range(from, to)?;
    let calendars: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM calendars WHERE account_id = ?")
        .bind(account.as_uuid())
        .fetch_all(storage.read().pool())
        .await
        .map_err(store::db("takvimler"))?;
    let calendars: Vec<CalendarId> = calendars.into_iter().map(CalendarId::from_uuid).collect();
    let periods: Vec<BusyPeriod> = store::occurrences(storage, &calendars, from, to)
        .await?
        .into_iter()
        .map(|o| BusyPeriod { start: o.start_utc.max(from), end: o.end_utc.min(to), show_as: o.show_as })
        .collect();
    Ok(merge_busy(&periods))
}

fn check_range(from: i64, to: i64) -> DomainResult<()> {
    if to <= from || to - from > MAX_RANGE_MS {
        return Err(DomainError::Validation("uygunluk aralığı boş veya 92 günden uzun".into()));
    }
    Ok(())
}

/// Hesabın uygunluğunu `VFREEBUSY` olarak yazar (yayın veya `REQUEST`'e yanıt).
///
/// # Errors
/// Aralık geçersizse veya depolama hatası.
pub async fn publish_ics(storage: &Storage, account: AccountId, from: i64, to: i64, now: i64, method: Option<Method>) -> DomainResult<String> {
    let busy = local_busy(storage, account, from, to).await?;
    let address = store::account_address(storage, account).await?;
    Ok(ical::write::write_freebusy(method, &address, (from, to), &busy, now))
}

/// Uygunluk kaynağı (yerel, Graph, EWS, CalDAV …).
#[async_trait]
pub trait FreeBusyProvider: Send + Sync {
    /// Adres başına `[from, to)` dolu dönemleri. Bilgisi olmayan adresler
    /// sonuçta yer almaz (bilinmiyor ≠ boş).
    ///
    /// # Errors
    /// Kaynak hatası.
    async fn busy(&self, addresses: &[String], from: i64, to: i64) -> DomainResult<HashMap<String, Vec<BusyPeriod>>>;
}

/// Yerel hesaplar için uygunluk (adres → hesap eşlemesiyle).
#[derive(Debug)]
pub struct LocalFreeBusy<'a> {
    storage: &'a Storage,
}

impl<'a> LocalFreeBusy<'a> {
    /// Yeni kaynak.
    #[must_use]
    pub const fn new(storage: &'a Storage) -> Self {
        Self { storage }
    }
}

#[async_trait]
impl FreeBusyProvider for LocalFreeBusy<'_> {
    async fn busy(&self, addresses: &[String], from: i64, to: i64) -> DomainResult<HashMap<String, Vec<BusyPeriod>>> {
        let mut out = HashMap::new();
        for address in addresses {
            let normalized = address.trim().to_lowercase();
            let account: Option<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM accounts WHERE lower(email_address) = ? LIMIT 1")
                .bind(&normalized)
                .fetch_optional(self.storage.read().pool())
                .await
                .map_err(store::db("hesap adresi"))?;
            if let Some(account) = account {
                out.insert(normalized, local_busy(self.storage, AccountId::from_uuid(account), from, to).await?);
            }
        }
        Ok(out)
    }
}

/// Çalışma saatleri (yerel duvar saati).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkingHours {
    /// Saat dilimi.
    pub tz: Tz,
    /// Gün başlangıcı.
    pub start: NaiveTime,
    /// Gün sonu.
    pub end: NaiveTime,
    /// Pazartesi = 0 … Pazar = 6.
    pub days: [bool; 7],
}

impl WorkingHours {
    /// Hafta içi 09:00–18:00.
    #[must_use]
    pub fn weekdays(tz: Tz) -> Self {
        Self {
            tz,
            start: NaiveTime::from_hms_opt(9, 0, 0).unwrap_or(NaiveTime::MIN),
            end: NaiveTime::from_hms_opt(18, 0, 0).unwrap_or(NaiveTime::MIN),
            days: [true, true, true, true, true, false, false],
        }
    }
}

/// Boş zaman arama seçenekleri.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotQuery {
    /// Aralık başlangıcı (UTC ms).
    pub from: i64,
    /// Aralık sonu (UTC ms).
    pub to: i64,
    /// Toplantı süresi.
    pub duration_ms: i64,
    /// Aday başlangıçların hizası (ör. 30 dk).
    pub step_ms: i64,
    /// Belirsiz (tentative) dönemleri dolu say.
    pub tentative_is_busy: bool,
    /// En fazla aday.
    pub limit: usize,
}

/// Tüm katılımcıların boş olduğu, çalışma saatlerine sığan aday zamanlar.
/// `busy` her katılımcının dolu dönemleridir (birleştirilmiş olması gerekmez).
///
/// # Errors
/// Aralık, süre veya adım geçersizse.
pub fn find_free_slots(busy: &[Vec<BusyPeriod>], hours: &WorkingHours, query: SlotQuery) -> DomainResult<Vec<(i64, i64)>> {
    check_range(query.from, query.to)?;
    if query.duration_ms <= 0 || query.step_ms <= 0 {
        return Err(DomainError::Validation("süre ve adım pozitif olmalı".into()));
    }
    let blocking: Vec<BusyPeriod> = busy
        .iter()
        .flatten()
        .copied()
        .filter(|p| match p.show_as {
            ShowAs::Free | ShowAs::WorkingElsewhere => false,
            ShowAs::Tentative => query.tentative_is_busy,
            ShowAs::Busy | ShowAs::OutOfOffice => true,
        })
        .collect();
    let blocking = merge_busy(&blocking);
    let mut slots = Vec::new();
    let Some(first) = hours.tz.timestamp_millis_opt(query.from).single() else { return Ok(slots) };
    let mut day = first.date_naive();
    loop {
        let window_start = local_to_utc(day.and_time(hours.start), hours.tz).timestamp_millis();
        if window_start >= query.to || slots.len() >= query.limit {
            break;
        }
        let weekday = usize::try_from(day.weekday().num_days_from_monday()).unwrap_or(0);
        if hours.days.get(weekday).copied().unwrap_or(false) {
            let window_end = local_to_utc(day.and_time(hours.end), hours.tz).timestamp_millis();
            let lo = window_start.max(query.from);
            let hi = window_end.min(query.to);
            collect_slots(&blocking, lo, hi, query, &mut slots);
        }
        let Some(next) = day.checked_add_signed(Duration::days(1)) else { break };
        day = next;
    }
    Ok(slots)
}

fn collect_slots(blocking: &[BusyPeriod], lo: i64, hi: i64, query: SlotQuery, out: &mut Vec<(i64, i64)>) {
    let mut gap_start = lo;
    let gaps = blocking
        .iter()
        .filter(|b| b.end > lo && b.start < hi)
        .map(|b| (b.start, b.end))
        .chain(std::iter::once((hi, hi)));
    for (busy_start, busy_end) in gaps {
        let gap_end = busy_start.min(hi);
        // Adım hizası: başlangıç, Unix zamanına göre step_ms katlarına yuvarlanır.
        let mut start = gap_start.div_euclid(query.step_ms) * query.step_ms;
        if start < gap_start {
            start += query.step_ms;
        }
        while start + query.duration_ms <= gap_end {
            if out.len() >= query.limit {
                return;
            }
            out.push((start, start + query.duration_ms));
            start += query.step_ms;
        }
        gap_start = gap_start.max(busy_end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: i64 = 3_600_000;

    fn p(start: i64, end: i64, show_as: ShowAs) -> BusyPeriod {
        BusyPeriod { start: start * H, end: end * H, show_as }
    }

    #[test]
    fn merge_overlaps_by_severity() {
        let merged = merge_busy(&[
            p(1, 4, ShowAs::Tentative),
            p(2, 3, ShowAs::Busy),
            p(3, 5, ShowAs::Tentative),
            p(6, 7, ShowAs::Free),
            p(8, 9, ShowAs::OutOfOffice),
            p(8, 10, ShowAs::Busy),
        ]);
        assert_eq!(
            merged,
            vec![
                p(1, 2, ShowAs::Tentative),
                p(2, 3, ShowAs::Busy),
                p(3, 5, ShowAs::Tentative),
                p(8, 9, ShowAs::OutOfOffice),
                p(9, 10, ShowAs::Busy),
            ]
        );
        assert!(merge_busy(&[]).is_empty());
    }

    #[test]
    fn free_slots_respect_hours_and_attendees() -> DomainResult<()> {
        // 2027-01-04 Pazartesi 00:00 İstanbul = 2027-01-03 21:00Z.
        let monday = chrono::NaiveDate::from_ymd_opt(2027, 1, 4).and_then(|d| d.and_hms_opt(0, 0, 0)).ok_or(DomainError::Validation("date".into()))?;
        let tz: Tz = chrono_tz::Europe::Istanbul;
        let base = local_to_utc(monday, tz).timestamp_millis();
        let at = |h: i64| base + h * H;
        let deniz = vec![BusyPeriod { start: at(9), end: at(12), show_as: ShowAs::Busy }];
        let ayse = vec![
            BusyPeriod { start: at(13), end: at(17), show_as: ShowAs::Busy },
            BusyPeriod { start: at(12), end: at(13), show_as: ShowAs::Tentative },
        ];
        let query = SlotQuery { from: base, to: base + 7 * 24 * H, duration_ms: H, step_ms: H / 2, tentative_is_busy: true, limit: 3 };
        let slots = find_free_slots(&[deniz.clone(), ayse.clone()], &WorkingHours::weekdays(tz), query)?;
        assert_eq!(slots, vec![(at(17), at(18)), (at(24 + 9), at(24 + 10)), (at(24 + 9) + H / 2, at(24 + 10) + H / 2)]);
        let lenient = SlotQuery { tentative_is_busy: false, limit: 1, ..query };
        assert_eq!(find_free_slots(&[deniz, ayse], &WorkingHours::weekdays(tz), lenient)?, vec![(at(12), at(13))]);
        assert!(find_free_slots(&[], &WorkingHours::weekdays(tz), SlotQuery { duration_ms: 0, ..query }).is_err());
        Ok(())
    }

    #[test]
    fn weekend_is_skipped() -> DomainResult<()> {
        let saturday = chrono::NaiveDate::from_ymd_opt(2027, 1, 2).and_then(|d| d.and_hms_opt(0, 0, 0)).ok_or(DomainError::Validation("date".into()))?;
        let tz = Tz::UTC;
        let base = local_to_utc(saturday, tz).timestamp_millis();
        let query = SlotQuery { from: base, to: base + 3 * 24 * H, duration_ms: H, step_ms: H, tentative_is_busy: true, limit: 1 };
        assert_eq!(find_free_slots(&[], &WorkingHours::weekdays(tz), query)?, vec![(base + (48 + 9) * H, base + (48 + 10) * H)]);
        Ok(())
    }
}
