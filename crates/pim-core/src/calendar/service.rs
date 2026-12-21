//! Takvim hizmeti: etkinlik kaydetme, oluşum önbelleği, `.ics` içe/dışa aktarım.

use super::recurrence::{Expansion, ExpansionLimits, expand};
use crate::ical::{self, IcalTime, IcsCalendar, IcsEvent, IcsPerson, ParseOptions, event_end_ms};
use crate::reminders;
use crate::store::{self, Occurrence};
use chrono_tz::Tz;
use rustlook_core::ids::{CalendarId, EventId, MessageId};
use rustlook_core::model::{BlobHash, EventAttendee, EventInstance, EventRecord, MyResponse, ReminderTarget};
use rustlook_core::ports::Clock;
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashMap;
use std::sync::Arc;
use storage_sync::Storage;

const DAY: i64 = 86_400_000;

/// Takvim hizmeti ayarları.
#[derive(Debug, Clone, Copy)]
pub struct CalendarConfig {
    /// Önbellek penceresinin geçmiş kısmı.
    pub past_ms: i64,
    /// Önbellek penceresinin gelecek kısmı.
    pub future_ms: i64,
    /// Açılım sınırları.
    pub limits: ExpansionLimits,
    /// `.ics` ayrıştırma seçenekleri.
    pub parse: ParseOptions,
}

impl Default for CalendarConfig {
    fn default() -> Self {
        Self { past_ms: 365 * DAY, future_ms: 730 * DAY, limits: ExpansionLimits::default(), parse: ParseOptions::default() }
    }
}

/// İçe aktarma raporu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Yeni etkinlikler.
    pub created: u64,
    /// Güncellenen etkinlikler.
    pub updated: u64,
    /// Daha eski `SEQUENCE` olduğu için atlananlar.
    pub stale: u64,
    /// Kaydedilen/güncellenen kayıtlar.
    pub event_ids: Vec<EventId>,
    /// Ayrıştırma ve eşleme uyarıları.
    pub warnings: Vec<String>,
}

/// Takvim hizmeti.
#[derive(Clone)]
pub struct CalendarService {
    storage: Arc<Storage>,
    clock: Arc<dyn Clock>,
    config: CalendarConfig,
}

impl std::fmt::Debug for CalendarService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CalendarService").field("config", &self.config).finish_non_exhaustive()
    }
}

impl CalendarService {
    /// Yeni hizmet.
    #[must_use]
    pub fn new(storage: Arc<Storage>, clock: Arc<dyn Clock>, config: CalendarConfig) -> Self {
        Self { storage, clock, config }
    }

    /// Depolama.
    #[must_use]
    pub fn storage(&self) -> &Arc<Storage> {
        &self.storage
    }

    /// Ayarlar.
    #[must_use]
    pub const fn config(&self) -> &CalendarConfig {
        &self.config
    }

    /// Şimdiki zaman (UTC ms).
    #[must_use]
    pub fn now(&self) -> i64 {
        self.clock.now_ms()
    }

    /// Etkinliği kaydeder, serinin oluşum önbelleğini ve hatırlatıcılarını
    /// yeniden hesaplar. Yeni `revision` döner.
    ///
    /// # Errors
    /// Doğrulama veya depolama hatası.
    pub async fn save_event(&self, event: EventRecord) -> DomainResult<i64> {
        let master = event.series_master_id.unwrap_or(event.id);
        let revision = self.storage.writer().save_event(event).await?;
        self.refresh_series(master).await?;
        Ok(revision)
    }

    /// Etkinliği siler; istisnaysa serinin önbelleğini yeniler.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn delete_event(&self, id: EventId) -> DomainResult<bool> {
        let master = store::load_event(&self.storage, id).await?.and_then(|e| e.series_master_id);
        let deleted = self.storage.writer().delete_event(id).await?;
        if let (true, Some(master)) = (deleted, master) {
            self.refresh_series(master).await?;
        }
        Ok(deleted)
    }

    /// Serinin oluşum önbelleğini yeniden yazar ve hatırlatıcılarını kurar.
    /// Tekrarsız etkinlikler pencereden bağımsız önbelleğe alınır. Kuralı
    /// açılamayan seri (bozuk RRULE) yalnız ilk oluşumuyla görünür.
    ///
    /// # Errors
    /// Seri yoksa veya depolama hatası.
    pub async fn refresh_series(&self, master: EventId) -> DomainResult<Expansion> {
        let record = store::load_event(&self.storage, master)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "calendar_event", id: master.to_string() })?;
        let exceptions = store::exceptions_of(&self.storage, master).await?;
        let now = self.now();
        let recurring = record.rrule.is_some() || !record.rdates.is_empty();
        let window = if recurring {
            (now.saturating_sub(self.config.past_ms), now.saturating_add(self.config.future_ms))
        } else {
            (i64::MIN / 4, i64::MAX / 4)
        };
        let expansion = match expand(&record, &exceptions, window, self.config.limits) {
            Ok(expansion) => expansion,
            Err(e) => {
                tracing::warn!(event = %master, error = %e, "seri açılamadı; yalnız ilk oluşum gösteriliyor");
                Expansion {
                    instances: vec![EventInstance {
                        event_id: record.id,
                        start_utc: record.start_utc,
                        end_utc: record.end_utc,
                        show_as: record.show_as,
                    }],
                    truncated: true,
                }
            }
        };
        if expansion.truncated {
            tracing::debug!(event = %master, "oluşum sınırına ulaşıldı");
        }
        self.storage.writer().replace_event_instances(master, expansion.instances.clone()).await?;
        reminders::reschedule(&self.storage, ReminderTarget::Event(master), now).await?;
        Ok(expansion)
    }

    /// Tüm serilerin önbelleğini kayan pencereye göre yeniler (günlük iş).
    /// Bir serinin hatası diğerlerini durdurmaz; yenilenen seri sayısını döndürür.
    ///
    /// # Errors
    /// Seri listesi okunamazsa.
    pub async fn refresh_all(&self) -> DomainResult<u64> {
        let mut refreshed = 0;
        for master in store::masters(&self.storage, true).await? {
            match self.refresh_series(master).await {
                Ok(_) => refreshed += 1,
                Err(e) => tracing::warn!(event = %master, error = %e, "seri yenilenemedi"),
            }
        }
        Ok(refreshed)
    }

    /// Takvimlerin `[from, to)` aralığındaki oluşumları (ızgara görünümü).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn occurrences(&self, calendars: &[CalendarId], from: i64, to: i64) -> DomainResult<Vec<Occurrence>> {
        store::occurrences(&self.storage, calendars, from, to).await
    }

    /// `.ics` metnini takvime aktarır (yayın/dışa aktarım dosyaları). Aynı
    /// UID'li kayıtlar güncellenir; daha düşük `SEQUENCE`'li sürümler atlanır.
    /// Davet yanıtlama mantığı [`crate::itip`]'tedir.
    ///
    /// # Errors
    /// Dosya ayrıştırılamazsa veya depolama hatası.
    pub async fn import_ics(
        &self,
        calendar_id: CalendarId,
        text: &str,
        source_message: Option<MessageId>,
        ics_blob: Option<BlobHash>,
    ) -> DomainResult<ImportReport> {
        let parsed = ical::parse_calendar(text, self.config.parse)?;
        self.import_parsed(calendar_id, &parsed, source_message, ics_blob, |_, _| {}).await
    }

    /// Ayrıştırılmış takvimi aktarır; `adjust` her kaydı kaydetmeden önce
    /// değiştirebilir (iTIP: benim yanıtım, durum).
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn import_parsed(
        &self,
        calendar_id: CalendarId,
        parsed: &IcsCalendar,
        source_message: Option<MessageId>,
        ics_blob: Option<BlobHash>,
        adjust: impl Fn(&IcsEvent, &mut EventRecord),
    ) -> DomainResult<ImportReport> {
        let (_, default_tz) = store::calendar_info(&self.storage, calendar_id).await?;
        let mut report = ImportReport { warnings: parsed.warnings.clone(), ..ImportReport::default() };
        let mut touched_masters: Vec<EventId> = Vec::new();
        let mut masters: HashMap<String, EventRecord> = HashMap::new();

        // Önce ana kayıtlar, sonra istisnalar.
        let mut ordered: Vec<&IcsEvent> = parsed.events.iter().filter(|e| e.recurrence_id.is_none()).collect();
        ordered.extend(parsed.events.iter().filter(|e| e.recurrence_id.is_some()));
        for ics in ordered {
            let master = match ics.recurrence_id {
                None => None,
                Some(_) => match masters.get(&ics.uid) {
                    Some(m) => Some(m.clone()),
                    None => match store::find_event(&self.storage, calendar_id, &ics.uid, None).await? {
                        Some(id) => store::load_event(&self.storage, id).await?,
                        None => None,
                    },
                },
            };
            if ics.recurrence_id.is_some() && master.is_none() {
                report.warnings.push(format!("{}: serisi olmayan istisna tekil etkinlik olarak alındı", ics.uid));
            }
            let master_tz = master.as_ref().and_then(|m| m.start_tz.parse::<Tz>().ok()).unwrap_or(default_tz);
            let recurrence_id = master.as_ref().and(ics.recurrence_id).map(|r| r.to_utc_ms(master_tz));
            let existing_id = store::find_event(&self.storage, calendar_id, &ics.uid, recurrence_id).await?;
            let existing = match existing_id {
                Some(id) => store::load_event(&self.storage, id).await?,
                None => None,
            };
            if let Some(old) = existing.as_ref()
                && ics.sequence < old.sequence
            {
                report.stale += 1;
                continue;
            }
            let mut record = record_from_ics(ics, calendar_id, default_tz, existing.as_ref());
            record.series_master_id = master.as_ref().map(|m| m.id);
            record.recurrence_id = recurrence_id;
            if record.series_master_id.is_some() {
                record.rrule = None;
            }
            record.source_message_id = source_message.or(record.source_message_id);
            record.ics_blob = ics_blob.or(record.ics_blob);
            adjust(ics, &mut record);
            self.storage.writer().save_event(record.clone()).await?;
            if existing.is_some() {
                report.updated += 1;
            } else {
                report.created += 1;
            }
            report.event_ids.push(record.id);
            let master_id = record.series_master_id.unwrap_or(record.id);
            if !touched_masters.contains(&master_id) {
                touched_masters.push(master_id);
            }
            if record.series_master_id.is_none() {
                if !ics.alarms_minutes_before.is_empty() {
                    reminders::set_reminders(&self.storage, ReminderTarget::Event(record.id), &ics.alarms_minutes_before, self.now())
                        .await?;
                }
                masters.insert(ics.uid.clone(), record);
            }
        }
        for master in touched_masters {
            self.refresh_series(master).await?;
        }
        Ok(report)
    }

    /// Takvimdeki tüm etkinlikleri (seriler istisnalarıyla) `.ics` olarak yazar.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn export_ics(&self, calendar_id: CalendarId) -> DomainResult<String> {
        let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
            "SELECT id FROM calendar_events WHERE calendar_id = ? ORDER BY series_master_id IS NOT NULL, start_utc",
        )
        .bind(calendar_id.as_uuid())
        .fetch_all(self.storage.read().pool())
        .await
        .map_err(store::db("dışa aktarılacak etkinlikler"))?;
        let mut events = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(event) = store::load_event(&self.storage, EventId::from_uuid(id)).await? {
                events.push(event);
            }
        }
        Ok(ical::write::write_events(None, &events, self.now()))
    }
}

/// Ayrıştırılmış `VEVENT`'ten kayıt üretir; mevcut kaydın kimliği, yerel
/// yanıtı ve kategorileri korunur.
#[must_use]
pub fn record_from_ics(ics: &IcsEvent, calendar_id: CalendarId, default_tz: Tz, existing: Option<&EventRecord>) -> EventRecord {
    let start_utc = ics.start.to_utc_ms(default_tz);
    let end = ics.end.unwrap_or(ics.start);
    let attendee = |p: &IcsPerson, organizer: bool| EventAttendee {
        address: p.address.clone(),
        display_name: p.name.clone(),
        role: p.role,
        status: p.status,
        rsvp: p.rsvp,
        is_organizer: organizer,
    };
    let mut attendees: Vec<EventAttendee> = ics.organizer.iter().map(|o| attendee(o, true)).collect();
    attendees.extend(ics.attendees.iter().map(|a| attendee(a, false)));
    EventRecord {
        id: existing.map_or_else(EventId::new, |e| e.id),
        calendar_id,
        series_master_id: None,
        remote_id: existing.and_then(|e| e.remote_id.clone()),
        ical_uid: ics.uid.clone(),
        recurrence_id: None,
        summary: ics.summary.clone(),
        description: ics.description.clone(),
        location: ics.location.clone(),
        start_utc,
        end_utc: event_end_ms(ics, default_tz),
        start_tz: ics.start.tz_name(default_tz),
        end_tz: end.tz_name(default_tz),
        is_all_day: matches!(ics.start, IcalTime::Date(_)),
        rrule: ics.rrule.clone(),
        rdates: ics.rdates.iter().map(|t| t.to_utc_ms(default_tz)).collect(),
        exdates: ics.exdates.iter().map(|t| t.to_utc_ms(default_tz)).collect(),
        status: ics.status,
        show_as: ics.show_as,
        visibility: ics.visibility,
        organizer: ics.organizer.as_ref().map(|o| o.address.clone()),
        my_response: existing.map_or(MyResponse::None, |e| e.my_response),
        sequence: ics.sequence,
        online_meeting_url: ics.meeting_url.clone(),
        source_message_id: existing.and_then(|e| e.source_message_id),
        ics_blob: existing.and_then(|e| e.ics_blob),
        etag: existing.and_then(|e| e.etag.clone()),
        attendees,
        categories: existing.map(|e| e.categories.clone()).unwrap_or_default(),
    }
}
