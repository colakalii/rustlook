//! Graph `POST /me/calendar/getSchedule` ile uzak uygunluk.
//!
//! Saatler `Prefer: outlook.timezone="UTC"` ile UTC istenir. Bir istekte en
//! fazla [`SCHEDULES_PER_REQUEST`] kişi sorulur; fazlası sırayla bölünür.

use super::client::GraphClient;
use crate::availability::{AttendeeAvailability, AvailabilityService, AvailabilityWindow, BusyStatus, format_utc, parse_utc};
use rustlook_core::{DomainError, DomainResult};
use serde::Deserialize;

/// Tek istekteki en fazla kişi.
pub const SCHEDULES_PER_REQUEST: usize = 20;

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    value: Vec<Schedule>,
}

#[derive(Deserialize)]
struct Schedule {
    #[serde(rename = "scheduleId")]
    schedule_id: String,
    #[serde(rename = "scheduleItems", default)]
    items: Vec<Item>,
    error: Option<ScheduleError>,
}

#[derive(Deserialize)]
struct ScheduleError {
    message: Option<String>,
}

#[derive(Deserialize)]
struct Item {
    status: String,
    start: Time,
    end: Time,
}

#[derive(Deserialize)]
struct Time {
    #[serde(rename = "dateTime")]
    date_time: String,
}

fn time(ms: i64) -> DomainResult<serde_json::Value> {
    let text = format_utc(ms).ok_or_else(|| DomainError::Validation("geçersiz zaman".into()))?;
    Ok(serde_json::json!({ "dateTime": text, "timeZone": "UTC" }))
}

fn convert(schedule: Schedule) -> AttendeeAvailability {
    let busy = schedule
        .items
        .into_iter()
        .filter_map(|item| {
            let status = BusyStatus::parse(&item.status);
            let (start_ms, end_ms) = (parse_utc(&item.start.date_time)?, parse_utc(&item.end.date_time)?);
            (status != BusyStatus::Free && end_ms > start_ms).then_some(AvailabilityWindow { start_ms, end_ms, status })
        })
        .collect();
    AttendeeAvailability {
        address: schedule.schedule_id,
        busy,
        error: schedule.error.map(|e| e.message.unwrap_or_else(|| "bilinmeyen hata".into())),
    }
}

#[async_trait::async_trait]
impl AvailabilityService for GraphClient {
    async fn availability(&self, addresses: &[String], from_ms: i64, to_ms: i64) -> DomainResult<Vec<AttendeeAvailability>> {
        let url = self.url(&["me", "calendar", "getSchedule"])?;
        let mut out = Vec::with_capacity(addresses.len());
        for chunk in addresses.chunks(SCHEDULES_PER_REQUEST) {
            let body = serde_json::json!({
                "schedules": chunk,
                "startTime": time(from_ms)?,
                "endTime": time(to_ms)?,
                "availabilityViewInterval": 30,
            });
            let response = self
                .execute("uygunluk", || self.post(url.clone()).header("Prefer", "outlook.timezone=\"UTC\"").json(&body))
                .await?;
            let parsed: Response = Self::json("uygunluk", response).await?;
            let mut by_address: Vec<AttendeeAvailability> = parsed.value.into_iter().map(convert).collect();
            // Sunucu sırayı korur; yine de adrese göre eşle, eksikleri hata say.
            for address in chunk {
                match by_address.iter().position(|a| a.address.eq_ignore_ascii_case(address)) {
                    Some(index) => out.push(by_address.swap_remove(index)),
                    None => out.push(AttendeeAvailability { address: address.clone(), busy: Vec::new(), error: Some("yanıtta yok".into()) }),
                }
            }
        }
        Ok(out)
    }
}
