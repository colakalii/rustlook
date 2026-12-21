//! iTIP/iMIP (RFC 5546/6047): gelen davetleri, iptalleri ve yanıtları takvime
//! işler; Kabul/Red/Belirsiz yanıtlarını `METHOD:REPLY` olarak üretir.
//!
//! Gönderim bu crate'in işi değildir: [`ItipService::respond`] gönderilecek
//! iletinin alıcısını, konusunu ve `.ics` gövdesini döndürür; uygulama katmanı
//! bunu `text/calendar; method=REPLY` parçası olarak SMTP/Graph ile yollar.

use crate::calendar::CalendarService;
use crate::ical::{self, IcsCalendar, IcsEvent, Method};
use crate::store;
use chrono_tz::Tz;
use rustlook_core::ids::{CalendarId, EventId, MessageId};
use rustlook_core::model::{
    AttendeeRole, AttendeeStatus, BlobHash, EventAttendee, EventRecord, EventStatus, MyResponse, ShowAs,
};
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashMap;

/// Takvim eki için okunacak en büyük metin.
const MAX_ICS_BYTES: usize = 4 * 1024 * 1024;

/// Bir `VEVENT` için yapılan işlem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItipAction {
    /// Davet/yayın takvime eklendi veya güncellendi.
    Saved(EventId),
    /// Etkinlik (veya tek oluşum) iptal edildi.
    Cancelled(EventId),
    /// Katılımcı yanıtı düzenleyenin kaydına işlendi.
    ReplyRecorded {
        /// Etkinlik.
        event: EventId,
        /// Yanıtlayan adres.
        attendee: String,
        /// Yeni durum.
        status: AttendeeStatus,
    },
    /// Daha eski `SEQUENCE`; atlandı.
    Stale(String),
    /// İşlenmedi (gerekçe ile).
    Ignored(String),
}

/// İşleme raporu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItipReport {
    /// `METHOD`.
    pub method: Method,
    /// Takvim.
    pub calendar_id: CalendarId,
    /// Bileşen başına işlem.
    pub actions: Vec<ItipAction>,
    /// Ayrıştırma uyarıları.
    pub warnings: Vec<String>,
}

/// Davete verilecek yanıt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Response {
    /// Kabul.
    Accept,
    /// Red.
    Decline,
    /// Belirsiz (geçici kabul).
    Tentative,
}

impl Response {
    const fn status(self) -> AttendeeStatus {
        match self {
            Self::Accept => AttendeeStatus::Accepted,
            Self::Decline => AttendeeStatus::Declined,
            Self::Tentative => AttendeeStatus::Tentative,
        }
    }

    const fn my_response(self) -> MyResponse {
        match self {
            Self::Accept => MyResponse::Accepted,
            Self::Decline => MyResponse::Declined,
            Self::Tentative => MyResponse::Tentative,
        }
    }

    /// Yanıt iletisinin konu öneki (Outlook ile aynı biçim).
    #[must_use]
    pub const fn subject_prefix(self) -> &'static str {
        match self {
            Self::Accept => "Kabul edildi",
            Self::Decline => "Reddedildi",
            Self::Tentative => "Belirsiz",
        }
    }
}

/// Gönderilmeye hazır iMIP yanıtı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItipResponse {
    /// Alıcı (düzenleyen).
    pub to: String,
    /// Konu (`Kabul edildi: …`).
    pub subject: String,
    /// `text/calendar` parçasının `Content-Type` değeri.
    pub content_type: &'static str,
    /// `.ics` gövdesi (`METHOD:REPLY`).
    pub ics: String,
    /// Güncellenmiş etkinlik.
    pub event_id: EventId,
    /// Red yanıtıyla etkinlik takvimden kaldırıldı mı (Outlook davranışı).
    pub removed_from_calendar: bool,
}

/// iTIP hizmeti.
#[derive(Debug, Clone)]
pub struct ItipService {
    calendar: CalendarService,
}

fn normalize(address: &str) -> String {
    let lower = address.trim().to_lowercase();
    lower.strip_prefix("mailto:").map_or_else(|| lower.clone(), |s| s.trim().to_owned())
}

fn my_response_from(status: AttendeeStatus) -> MyResponse {
    match status {
        AttendeeStatus::Accepted => MyResponse::Accepted,
        AttendeeStatus::Declined => MyResponse::Declined,
        AttendeeStatus::Tentative => MyResponse::Tentative,
        AttendeeStatus::NeedsAction | AttendeeStatus::Delegated => MyResponse::NeedsAction,
    }
}

impl ItipService {
    /// Yeni hizmet.
    #[must_use]
    pub const fn new(calendar: CalendarService) -> Self {
        Self { calendar }
    }

    /// E-postanın takvim eklerini işler (`text/calendar` veya `.ics`). Ek
    /// yoksa `Ok(vec![])`. Takvim: aynı UID'li etkinliğin takvimi, yoksa
    /// hesabın varsayılan takvimi.
    ///
    /// # Errors
    /// E-posta yoksa, hesapta takvim yoksa veya depolama hatası.
    pub async fn process_message(&self, message: MessageId) -> DomainResult<Vec<ItipReport>> {
        let storage = self.calendar.storage();
        let seed = store::message_seed(storage, message)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "message", id: message.to_string() })?;
        let me = store::account_address(storage, seed.account_id).await?;
        let mut reports = Vec::new();
        for part in seed.calendar_parts {
            let (text, truncated) = store::read_blob_text(storage, &part, MAX_ICS_BYTES).await?;
            if truncated {
                tracing::warn!(message = %message, "takvim eki çok büyük; atlandı");
                continue;
            }
            let parsed = ical::parse_calendar(&text, self.calendar.config().parse)?;
            let Some(first) = parsed.events.first() else { continue };
            let calendar_id = match store::find_masters_by_uid(storage, seed.account_id, &first.uid).await?.first() {
                Some(id) => store::load_event(storage, *id).await?.map(|e| e.calendar_id),
                None => None,
            };
            let calendar_id = match calendar_id {
                Some(id) => id,
                None => store::default_calendar(storage, seed.account_id)
                    .await?
                    .ok_or_else(|| DomainError::Validation("hesapta takvim yok".into()))?,
            };
            reports.push(self.process_calendar(calendar_id, &me, &parsed, Some(message), Some(part)).await?);
        }
        Ok(reports)
    }

    /// Ayrıştırılmış iTIP nesnesini `me` adresli kullanıcı adına işler.
    ///
    /// - `PUBLISH`/`REQUEST`/`ADD`: kaydet/güncelle. Benim yanıtım,
    ///   `SEQUENCE` artmadıysa korunur; arttıysa (önemli değişiklik)
    ///   davetteki `PARTSTAT`'tan alınır.
    /// - `CANCEL`: etkinliği veya tek oluşumu iptal eder.
    /// - `REPLY`: düzenleyen bensem katılımcının durumunu günceller.
    /// - `REFRESH`/`COUNTER`/`DECLINECOUNTER`: kullanıcı onayı gerekir;
    ///   [`ItipAction::Ignored`] ile raporlanır.
    ///
    /// # Errors
    /// Depolama hatası.
    pub async fn process_calendar(
        &self,
        calendar_id: CalendarId,
        me: &str,
        parsed: &IcsCalendar,
        source_message: Option<MessageId>,
        ics_blob: Option<BlobHash>,
    ) -> DomainResult<ItipReport> {
        let me = normalize(me);
        let method = parsed.method.unwrap_or(Method::Publish);
        let mut report = ItipReport { method, calendar_id, actions: Vec::new(), warnings: parsed.warnings.clone() };
        match method {
            Method::Publish | Method::Request | Method::Add => {
                self.apply_request(calendar_id, &me, parsed, source_message, ics_blob, &mut report).await?;
            }
            Method::Cancel => {
                for ics in &parsed.events {
                    let action = self.apply_cancel(calendar_id, ics).await?;
                    report.actions.push(action);
                }
            }
            Method::Reply => {
                for ics in &parsed.events {
                    let action = self.apply_reply(calendar_id, &me, ics).await?;
                    report.actions.push(action);
                }
            }
            Method::Refresh | Method::Counter | Method::DeclineCounter => {
                for ics in &parsed.events {
                    report.actions.push(ItipAction::Ignored(format!("{}: {} kullanıcı onayı gerektirir", ics.uid, method.as_str())));
                }
            }
        }
        Ok(report)
    }

    async fn apply_request(
        &self,
        calendar_id: CalendarId,
        me: &str,
        parsed: &IcsCalendar,
        source_message: Option<MessageId>,
        ics_blob: Option<BlobHash>,
        report: &mut ItipReport,
    ) -> DomainResult<()> {
        let storage = self.calendar.storage();
        // Mevcut ana kayıtların SEQUENCE değerleri: önemli değişiklik tespiti.
        let mut old_sequences: HashMap<String, u32> = HashMap::new();
        for ics in parsed.events.iter().filter(|e| e.recurrence_id.is_none()) {
            if let Some(id) = store::find_event(storage, calendar_id, &ics.uid, None).await?
                && let Some(event) = store::load_event(storage, id).await?
            {
                old_sequences.insert(ics.uid.clone(), event.sequence);
            }
        }
        let imported = self
            .calendar
            .import_parsed(calendar_id, parsed, source_message, ics_blob, |ics, record| {
                adjust_my_response(me, ics, record, old_sequences.get(&ics.uid).copied());
            })
            .await?;
        // İçe aktarma raporu ayrıştırma uyarılarıyla başlar; yalnız yenileri ekle.
        report.warnings.extend(imported.warnings.into_iter().skip(parsed.warnings.len()));
        report.actions.extend(imported.event_ids.into_iter().map(ItipAction::Saved));
        for _ in 0..imported.stale {
            report.actions.push(ItipAction::Stale("daha eski SEQUENCE".into()));
        }
        Ok(())
    }

    async fn find_target(&self, calendar_id: CalendarId, ics: &IcsEvent) -> DomainResult<(Option<EventRecord>, Option<EventRecord>)> {
        let storage = self.calendar.storage();
        let master = match store::find_event(storage, calendar_id, &ics.uid, None).await? {
            Some(id) => store::load_event(storage, id).await?,
            None => None,
        };
        let Some(recurrence) = ics.recurrence_id else { return Ok((master, None)) };
        let Some(master) = master else { return Ok((None, None)) };
        let tz = master.start_tz.parse::<Tz>().unwrap_or(Tz::UTC);
        let recurrence_ms = recurrence.to_utc_ms(tz);
        let exception = match store::find_event(storage, calendar_id, &ics.uid, Some(recurrence_ms)).await? {
            Some(id) => store::load_event(storage, id).await?,
            None => None,
        };
        Ok((Some(master), exception))
    }

    async fn apply_cancel(&self, calendar_id: CalendarId, ics: &IcsEvent) -> DomainResult<ItipAction> {
        let (master, exception) = self.find_target(calendar_id, ics).await?;
        let Some(master) = master else {
            return Ok(ItipAction::Ignored(format!("{}: iptal edilecek etkinlik bulunamadı", ics.uid)));
        };
        let mut target = match (ics.recurrence_id, exception) {
            (None, _) => master.clone(),
            (Some(_), Some(exception)) => exception,
            (Some(recurrence), None) => {
                // Tek oluşumun iptali: iptal edilmiş istisna kaydı oluştur.
                let tz = master.start_tz.parse::<Tz>().unwrap_or(Tz::UTC);
                let recurrence_ms = recurrence.to_utc_ms(tz);
                let duration = master.end_utc - master.start_utc;
                EventRecord {
                    id: EventId::new(),
                    series_master_id: Some(master.id),
                    recurrence_id: Some(recurrence_ms),
                    start_utc: recurrence_ms,
                    end_utc: recurrence_ms + duration,
                    rrule: None,
                    rdates: Vec::new(),
                    exdates: Vec::new(),
                    remote_id: None,
                    etag: None,
                    ..master.clone()
                }
            }
        };
        if ics.sequence < target.sequence {
            return Ok(ItipAction::Stale(ics.uid.clone()));
        }
        target.status = EventStatus::Cancelled;
        target.show_as = ShowAs::Free;
        target.sequence = ics.sequence.max(target.sequence);
        let id = target.id;
        self.calendar.save_event(target).await?;
        Ok(ItipAction::Cancelled(id))
    }

    async fn apply_reply(&self, calendar_id: CalendarId, me: &str, ics: &IcsEvent) -> DomainResult<ItipAction> {
        let (master, exception) = self.find_target(calendar_id, ics).await?;
        let Some(master) = master else {
            return Ok(ItipAction::Ignored(format!("{}: yanıtlanan etkinlik bulunamadı", ics.uid)));
        };
        if master.organizer.as_deref().map(normalize).as_deref() != Some(me) {
            return Ok(ItipAction::Ignored(format!("{}: düzenleyen ben değilim", ics.uid)));
        }
        let Some(replier) = ics.attendees.first() else {
            return Ok(ItipAction::Ignored(format!("{}: yanıtta katılımcı yok", ics.uid)));
        };
        let mut target = exception.unwrap_or(master);
        let address = normalize(&replier.address);
        match target.attendees.iter_mut().find(|a| !a.is_organizer && normalize(&a.address) == address) {
            Some(attendee) => {
                attendee.status = replier.status;
                attendee.rsvp = false;
            }
            None => target.attendees.push(EventAttendee {
                address: address.clone(),
                display_name: replier.name.clone(),
                role: AttendeeRole::Optional,
                status: replier.status,
                rsvp: false,
                is_organizer: false,
            }),
        }
        let id = target.id;
        self.calendar.save_event(target).await?;
        Ok(ItipAction::ReplyRecorded { event: id, attendee: address, status: replier.status })
    }

    /// Davete yanıt verir: kendi durumumu kaydeder ve düzenleyene
    /// gönderilecek `REPLY`'ı üretir. Outlook gibi, reddedilen toplantı
    /// takvimden kaldırılır: seri/tekil etkinlik silinir, tek oluşum
    /// (istisna) iptal edilmiş olarak işaretlenir ve ızgarada görünmez.
    ///
    /// # Errors
    /// Etkinlik yoksa, düzenleyeni yoksa veya düzenleyen bensem.
    pub async fn respond(&self, event_id: EventId, response: Response, comment: Option<&str>) -> DomainResult<ItipResponse> {
        let storage = self.calendar.storage();
        let mut event = store::load_event(storage, event_id)
            .await?
            .ok_or_else(|| DomainError::NotFound { entity: "calendar_event", id: event_id.to_string() })?;
        let organizer = event
            .organizer
            .clone()
            .filter(|o| !o.trim().is_empty())
            .ok_or_else(|| DomainError::Validation("düzenleyeni olmayan etkinliğe yanıt verilemez".into()))?;
        let (account, _) = store::calendar_info(storage, event.calendar_id).await?;
        let me = store::account_address(storage, account).await?;
        if normalize(&organizer) == me {
            return Err(DomainError::Validation("kendi düzenlediğiniz toplantıya yanıt verilemez".into()));
        }
        let status = response.status();
        let index = match event.attendees.iter().position(|a| !a.is_organizer && normalize(&a.address) == me) {
            Some(index) => index,
            None => {
                event.attendees.push(EventAttendee {
                    address: me.clone(),
                    display_name: None,
                    role: AttendeeRole::Required,
                    status,
                    rsvp: false,
                    is_organizer: false,
                });
                event.attendees.len() - 1
            }
        };
        let me_attendee = match event.attendees.get_mut(index) {
            Some(attendee) => {
                attendee.status = status;
                attendee.rsvp = false;
                attendee.clone()
            }
            None => return Err(DomainError::Validation("katılımcı listesi tutarsız".into())),
        };
        event.my_response = response.my_response();
        event.show_as = match response {
            Response::Accept => ShowAs::Busy,
            Response::Tentative => ShowAs::Tentative,
            Response::Decline => ShowAs::Free,
        };
        let ics = ical::write::write_reply(&event, &me_attendee, comment, self.calendar.now());
        let subject = format!("{}: {}", response.subject_prefix(), event.summary);
        let removed_from_calendar = response == Response::Decline;
        match (response, event.series_master_id) {
            (Response::Decline, None) => {
                self.calendar.delete_event(event_id).await?;
            }
            (Response::Decline, Some(_)) => {
                event.status = EventStatus::Cancelled;
                self.calendar.save_event(event).await?;
            }
            _ => {
                self.calendar.save_event(event).await?;
            }
        }
        Ok(ItipResponse {
            to: organizer,
            subject,
            content_type: "text/calendar; method=REPLY; charset=UTF-8",
            ics,
            event_id,
            removed_from_calendar,
        })
    }
}

/// Gelen davette benim yanıtımı belirler.
fn adjust_my_response(me: &str, ics: &IcsEvent, record: &mut EventRecord, old_sequence: Option<u32>) {
    if ics.organizer.as_ref().is_some_and(|o| normalize(&o.address) == me) {
        record.my_response = MyResponse::Organizer;
        return;
    }
    let Some(mine) = ics.attendees.iter().find(|a| normalize(&a.address) == me) else { return };
    let major_change = old_sequence.is_none_or(|old| ics.sequence > old);
    let keep_local = !major_change && !matches!(record.my_response, MyResponse::None | MyResponse::NeedsAction);
    if keep_local {
        // Yerel yanıtı katılımcı listesine de yansıt.
        let status = match record.my_response {
            MyResponse::Accepted => AttendeeStatus::Accepted,
            MyResponse::Declined => AttendeeStatus::Declined,
            MyResponse::Tentative => AttendeeStatus::Tentative,
            _ => mine.status,
        };
        if let Some(a) = record.attendees.iter_mut().find(|a| !a.is_organizer && normalize(&a.address) == me) {
            a.status = status;
        }
    } else {
        record.my_response = my_response_from(mine.status);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_strips_mailto_and_case() {
        assert_eq!(normalize(" MAILTO:Deniz@Example.COM "), "deniz@example.com");
    }

    #[test]
    fn response_prefixes() {
        assert_eq!(Response::Accept.subject_prefix(), "Kabul edildi");
        assert_eq!(Response::Decline.my_response(), MyResponse::Declined);
        assert_eq!(Response::Tentative.status(), AttendeeStatus::Tentative);
    }
}
