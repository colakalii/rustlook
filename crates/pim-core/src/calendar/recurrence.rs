//! RRULE / RDATE / EXDATE açılımı ve seri istisnaları (RFC 5545 §3.8.5).
//!
//! Kural, ana kaydın **yerel** saat diliminde açılır: her hafta 09:00 olan bir
//! toplantı yaz saati geçişinden sonra da yerel 09:00'da kalır. Açılım
//! `rrule` kütüphanesinin doğrulama sınırlarıyla ve ayrıca oluşum sayısı
//! sınırıyla yapılır; kütüphanede beklenmedik bir panik olursa hata olarak
//! yakalanır (seri açılamaz, uygulama düşmez).

use chrono::{DateTime, Utc};
use rustlook_core::model::{EventInstance, EventRecord, EventStatus};
use rustlook_core::{DomainError, DomainResult};
use rrule::{RRule, RRuleSet, Unvalidated};
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Açılım sınırları.
#[derive(Debug, Clone, Copy)]
pub struct ExpansionLimits {
    /// Pencere içindeki en fazla oluşum.
    pub max_instances: usize,
}

impl Default for ExpansionLimits {
    fn default() -> Self {
        Self { max_instances: 5_000 }
    }
}

/// Açılım sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expansion {
    /// Pencereyle kesişen oluşumlar (başlangıca göre sıralı).
    pub instances: Vec<EventInstance>,
    /// Sınır yüzünden kesildi mi.
    pub truncated: bool,
}

fn invalid(message: impl Into<String>) -> DomainError {
    DomainError::Validation(message.into())
}

fn to_rrule_tz(ms: i64, tz: rrule::Tz) -> DomainResult<DateTime<rrule::Tz>> {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|d| d.with_timezone(&tz))
        .ok_or_else(|| invalid("zaman aralık dışında"))
}

/// Ana kaydın kuralından (ve RDATE'lerinden, EXDATE'ler düşülmüş) `[from, to)`
/// aralığındaki oluşum başlangıçlarını (UTC ms) üretir.
///
/// # Errors
/// RRULE bozuk veya `rrule` doğrulamasından geçmiyorsa.
pub fn occurrence_starts(master: &EventRecord, from: i64, to: i64, limit: usize) -> DomainResult<(Vec<i64>, bool)> {
    let Some(rule_text) = master.rrule.as_deref() else {
        let mut starts: Vec<i64> = std::iter::once(master.start_utc).chain(master.rdates.iter().copied()).collect();
        starts.retain(|s| !master.exdates.contains(s) && *s >= from && *s < to);
        starts.sort_unstable();
        starts.dedup();
        let truncated = starts.len() > limit;
        starts.truncate(limit);
        return Ok((starts, truncated));
    };
    let tz = if master.is_all_day {
        rrule::Tz::UTC
    } else {
        rrule::Tz::Tz(master.start_tz.parse::<chrono_tz::Tz>().unwrap_or(chrono_tz::Tz::UTC))
    };
    let rule_text = rule_text.trim().trim_start_matches("RRULE:").to_owned();
    let dtstart = to_rrule_tz(master.start_utc, tz)?;
    let rdates = master.rdates.iter().map(|ms| to_rrule_tz(*ms, tz)).collect::<DomainResult<Vec<_>>>()?;
    let exdates = master.exdates.iter().map(|ms| to_rrule_tz(*ms, tz)).collect::<DomainResult<Vec<_>>>()?;
    let after = to_rrule_tz(from, tz)?;
    let before = to_rrule_tz(to, tz)?;
    let cap = u16::try_from(limit.saturating_add(1)).unwrap_or(u16::MAX);

    let computed = catch_unwind(AssertUnwindSafe(move || -> Result<rrule::RRuleResult, String> {
        let rule: RRule<Unvalidated> = rule_text.parse().map_err(|e: rrule::RRuleError| e.to_string())?;
        let set: RRuleSet = rule.build(dtstart).map_err(|e| e.to_string())?;
        Ok(set.set_rdates(rdates).set_exdates(exdates).after(after).before(before).all(cap))
    }))
    .map_err(|_| invalid("tekrar kuralı açılırken iç hata"))?
    .map_err(|e| invalid(format!("geçersiz tekrar kuralı: {e}")))?;

    let mut starts: Vec<i64> = computed
        .dates
        .iter()
        .map(DateTime::timestamp_millis)
        .filter(|s| *s >= from && *s < to)
        .collect();
    starts.sort_unstable();
    starts.dedup();
    let truncated = starts.len() > limit || (computed.limited && computed.dates.len() >= usize::from(cap));
    starts.truncate(limit);
    Ok((starts, truncated))
}

/// Seriyi `[window.0, window.1)` penceresinde açar. İstisnalar özgün
/// oluşumun yerini alır (`RECURRENCE-ID` eşleşmesi); iptal edilmiş istisnalar
/// oluşumu kaldırır. İptal edilmiş seri hiç oluşum üretmez.
///
/// # Errors
/// RRULE bozuksa.
pub fn expand(
    master: &EventRecord,
    exceptions: &[EventRecord],
    window: (i64, i64),
    limits: ExpansionLimits,
) -> DomainResult<Expansion> {
    if master.status == EventStatus::Cancelled {
        return Ok(Expansion { instances: Vec::new(), truncated: false });
    }
    let duration = (master.end_utc - master.start_utc).max(0);
    let overrides: HashMap<i64, &EventRecord> =
        exceptions.iter().filter_map(|e| e.recurrence_id.map(|r| (r, e))).collect();
    // Pencereden önce başlayıp içine taşan oluşumlar da dahil.
    let (starts, truncated) =
        occurrence_starts(master, window.0.saturating_sub(duration), window.1, limits.max_instances)?;

    let intersects = |start: i64, end: i64| start < window.1 && (end > window.0 || (end == start && start >= window.0));
    let mut instances: Vec<EventInstance> = starts
        .into_iter()
        .filter(|s| !overrides.contains_key(s))
        .map(|start| EventInstance { event_id: master.id, start_utc: start, end_utc: start + duration, show_as: master.show_as })
        .filter(|i| intersects(i.start_utc, i.end_utc))
        .collect();
    for exception in exceptions {
        if exception.status != EventStatus::Cancelled && intersects(exception.start_utc, exception.end_utc) {
            instances.push(EventInstance {
                event_id: exception.id,
                start_utc: exception.start_utc,
                end_utc: exception.end_utc,
                show_as: exception.show_as,
            });
        }
    }
    instances.sort_by_key(|i| (i.start_utc, i.event_id));
    let truncated = truncated || instances.len() > limits.max_instances;
    instances.truncate(limits.max_instances);
    Ok(Expansion { instances, truncated })
}

/// `after`'dan sonraki (dahil değil) ilk oluşum başlangıcı; kural en fazla
/// `horizon_ms` ileriye bakar. Görev tekrarı ve hatırlatıcılar için.
///
/// # Errors
/// RRULE bozuksa.
pub fn next_start_after(master: &EventRecord, after: i64, horizon_ms: i64) -> DomainResult<Option<i64>> {
    let (starts, _) = occurrence_starts(master, after.saturating_add(1), after.saturating_add(horizon_ms), 1)?;
    Ok(starts.first().copied())
}

#[cfg(test)]
mod tests;
