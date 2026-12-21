//! Çevrim içi toplantı oluşturma: Google Takvim + Google Meet ve Microsoft
//! Graph + Teams.
//!
//! Etkinlik kullanıcının bulut takviminde oluşturulur; katılımcılara davetleri
//! sağlayıcının kendisi gönderir (Google `sendUpdates=all`, Graph etkinliğe
//! katılımcı eklenince). Bu modül yalnız HTTP isteğini kurar ve yanıtı
//! çözer; token'ı çağıran verir.

// `serde_json::Value` dizinlemesi okurken panik etmez (yoksa `Null` döner);
// yazılan gövdeler her zaman nesnedir.
#![allow(clippy::indexing_slicing)]

use chrono::{SecondsFormat, TimeZone, Utc};
use rustlook_core::{DomainError, DomainResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Google Takvim etkinlik uç noktası (birincil takvim).
pub const GOOGLE_EVENTS_URL: &str = "https://www.googleapis.com/calendar/v3/calendars/primary/events";
/// Microsoft Graph etkinlik uç noktası.
pub const GRAPH_EVENTS_URL: &str = "https://graph.microsoft.com/v1.0/me/events";

/// Yanıt gövdesi üst sınırı.
const MAX_RESPONSE_BYTES: usize = 512 * 1024;

/// Toplantı sağlayıcısı.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingProvider {
    /// Google Takvim + Google Meet.
    GoogleMeet,
    /// Microsoft 365 takvimi + Teams.
    Teams,
}

/// Oluşturulacak toplantı.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingRequest {
    /// Konu.
    pub subject: String,
    /// Başlangıç (UTC ms).
    pub start: i64,
    /// Bitiş (UTC ms).
    pub end: i64,
    /// Katılımcı adresleri.
    #[serde(default)]
    pub attendees: Vec<String>,
    /// Açıklama (düz metin).
    #[serde(default)]
    pub description: Option<String>,
    /// Konum (isteğe bağlı).
    #[serde(default)]
    pub location: Option<String>,
}

impl MeetingRequest {
    /// Alanları denetler; boşlukları kırpılmış kopyayı döner.
    ///
    /// # Errors
    /// Konu boş, bitiş başlangıçtan önce veya adres geçersizse.
    pub fn validated(&self) -> DomainResult<Self> {
        let subject = self.subject.trim();
        if subject.is_empty() {
            return Err(DomainError::Validation("toplantı konusu boş olamaz".into()));
        }
        if self.end <= self.start {
            return Err(DomainError::Validation("bitiş saati başlangıçtan sonra olmalı".into()));
        }
        let mut attendees: Vec<String> = Vec::new();
        for address in &self.attendees {
            let address = address.trim().trim_matches(|c| c == '<' || c == '>').to_owned();
            if address.is_empty() {
                continue;
            }
            if !address.contains('@') || address.contains(char::is_whitespace) {
                return Err(DomainError::Validation(format!("geçersiz katılımcı adresi: {address}")));
            }
            if !attendees.iter().any(|a| a.eq_ignore_ascii_case(&address)) {
                attendees.push(address);
            }
        }
        Ok(Self {
            subject: subject.to_owned(),
            start: self.start,
            end: self.end,
            attendees,
            description: self.description.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
            location: self.location.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
        })
    }
}

/// Oluşturulan toplantı.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingCreated {
    /// Katılma bağlantısı (Meet / Teams).
    pub join_url: String,
    /// Etkinliğin takvimdeki web adresi.
    pub web_link: Option<String>,
    /// Sağlayıcıdaki etkinlik kimliği.
    pub remote_id: String,
    /// iCalendar UID (yerel takvime kaydetmek için).
    pub ical_uid: Option<String>,
    /// Davet gönderen (düzenleyen) adres.
    pub organizer: Option<String>,
}

fn rfc3339(ms: i64) -> DomainResult<String> {
    Utc.timestamp_millis_opt(ms)
        .single()
        .map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true))
        .ok_or_else(|| DomainError::Validation("geçersiz tarih".into()))
}

/// Google Takvim `events.insert` gövdesi (Meet bağlantısı istenir).
///
/// # Errors
/// Geçersiz tarih.
pub fn google_body(request: &MeetingRequest, request_id: &str) -> DomainResult<Value> {
    let mut body = json!({
        "summary": request.subject,
        "start": { "dateTime": rfc3339(request.start)? },
        "end": { "dateTime": rfc3339(request.end)? },
        "attendees": request.attendees.iter().map(|a| json!({ "email": a })).collect::<Vec<_>>(),
        "conferenceData": {
            "createRequest": {
                "requestId": request_id,
                "conferenceSolutionKey": { "type": "hangoutsMeet" }
            }
        }
    });
    if let Some(description) = &request.description {
        body["description"] = json!(description);
    }
    if let Some(location) = &request.location {
        body["location"] = json!(location);
    }
    Ok(body)
}

/// Google yanıtından katılma bağlantısı. Konferans henüz hazır değilse
/// (`pending`) `Ok(None)`.
///
/// # Errors
/// Konferans oluşturulamadıysa veya yanıt beklenmedikse.
pub fn parse_google(value: &Value) -> DomainResult<Option<MeetingCreated>> {
    let remote_id = value["id"]
        .as_str()
        .ok_or_else(|| DomainError::Integrity("Google Takvim yanıtında etkinlik kimliği yok".into()))?
        .to_owned();
    let status = value["conferenceData"]["createRequest"]["status"]["statusCode"].as_str();
    if status == Some("failure") {
        return Err(DomainError::Validation(
            "Google etkinliği oluşturdu ama Meet bağlantısı veremedi (hesapta Google Meet kapalı olabilir)".into(),
        ));
    }
    let join_url = value["hangoutLink"].as_str().map(str::to_owned).or_else(|| {
        value["conferenceData"]["entryPoints"]
            .as_array()?
            .iter()
            .find(|e| e["entryPointType"].as_str() == Some("video"))
            .and_then(|e| e["uri"].as_str())
            .map(str::to_owned)
    });
    let Some(join_url) = join_url else {
        return if status == Some("pending") || status.is_none() {
            Ok(None)
        } else {
            Err(DomainError::Integrity("Google yanıtında Meet bağlantısı yok".into()))
        };
    };
    Ok(Some(MeetingCreated {
        join_url,
        web_link: value["htmlLink"].as_str().map(str::to_owned),
        remote_id,
        ical_uid: value["iCalUID"].as_str().map(str::to_owned),
        organizer: value["organizer"]["email"].as_str().map(str::to_owned),
    }))
}

/// Graph `POST /me/events` gövdesi (Teams toplantısı istenir).
///
/// # Errors
/// Geçersiz tarih.
pub fn graph_body(request: &MeetingRequest) -> DomainResult<Value> {
    // Graph `dateTime` alanı bölge bilgisi taşımaz; `timeZone` ayrı verilir.
    let naive = |ms: i64| -> DomainResult<String> {
        Utc.timestamp_millis_opt(ms)
            .single()
            .map(|t| t.format("%Y-%m-%dT%H:%M:%S").to_string())
            .ok_or_else(|| DomainError::Validation("geçersiz tarih".into()))
    };
    let mut body = json!({
        "subject": request.subject,
        "start": { "dateTime": naive(request.start)?, "timeZone": "UTC" },
        "end": { "dateTime": naive(request.end)?, "timeZone": "UTC" },
        "attendees": request.attendees.iter().map(|a| json!({
            "emailAddress": { "address": a },
            "type": "required"
        })).collect::<Vec<_>>(),
        "isOnlineMeeting": true,
        "onlineMeetingProvider": "teamsForBusiness"
    });
    if let Some(description) = &request.description {
        body["body"] = json!({ "contentType": "text", "content": description });
    }
    if let Some(location) = &request.location {
        body["location"] = json!({ "displayName": location });
    }
    Ok(body)
}

/// Graph yanıtından katılma bağlantısı.
///
/// # Errors
/// Teams bağlantısı yoksa (kişisel hesap veya Teams lisansı yok).
pub fn parse_graph(value: &Value) -> DomainResult<MeetingCreated> {
    let remote_id = value["id"]
        .as_str()
        .ok_or_else(|| DomainError::Integrity("Graph yanıtında etkinlik kimliği yok".into()))?
        .to_owned();
    let join_url = value["onlineMeeting"]["joinUrl"]
        .as_str()
        .or_else(|| value["onlineMeetingUrl"].as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DomainError::Validation(
                "etkinlik oluşturuldu ama Teams bağlantısı gelmedi; hesabın Teams lisansı olan bir iş/okul hesabı olması gerekir"
                    .into(),
            )
        })?
        .to_owned();
    Ok(MeetingCreated {
        join_url,
        web_link: value["webLink"].as_str().map(str::to_owned),
        remote_id,
        ical_uid: value["iCalUId"].as_str().map(str::to_owned),
        organizer: value["organizer"]["emailAddress"]["address"].as_str().map(str::to_owned),
    })
}

/// Sağlayıcı hata gövdesinden okunur ileti (`error.message`).
fn error_message(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    value["error"]["message"]
        .as_str()
        .or_else(|| value["error_description"].as_str())
        .or_else(|| value["error"].as_str())
        .map(str::to_owned)
}

async fn read_json(response: reqwest::Response, what: &str) -> DomainResult<Value> {
    let status = response.status();
    let mut body = Vec::new();
    let mut response = response;
    while let Some(chunk) = response.chunk().await.map_err(|e| DomainError::Network(format!("{what}: {e}")))? {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(DomainError::Integrity(format!("{what}: yanıt çok büyük")));
        }
        body.extend_from_slice(&chunk);
    }
    if status.is_success() {
        return serde_json::from_slice(&body).map_err(|e| DomainError::Integrity(format!("{what}: yanıt çözülemedi: {e}")));
    }
    let detail = error_message(&body).unwrap_or_else(|| status.to_string());
    Err(match status.as_u16() {
        401 => DomainError::AuthRequired(format!("{what}: oturum geçersiz ({detail})")),
        403 => DomainError::Validation(format!("{what}: izin yok ({detail})")),
        _ => DomainError::Network(format!("{what}: {detail}")),
    })
}

/// Google Takvim'de Meet bağlantılı etkinlik oluşturur ve davetleri gönderir.
///
/// # Errors
/// Ağ, yetki veya sağlayıcı hatası.
pub async fn create_google_meet(
    http: &reqwest::Client,
    access_token: &str,
    request: &MeetingRequest,
    request_id: &str,
) -> DomainResult<MeetingCreated> {
    let body = google_body(request, request_id)?;
    let response = http
        .post(format!("{GOOGLE_EVENTS_URL}?conferenceDataVersion=1&sendUpdates=all"))
        .bearer_auth(access_token)
        .json(&body)
        .send()
        .await
        .map_err(|e| DomainError::Network(format!("Google Takvim: {e}")))?;
    let mut value = read_json(response, "Google Takvim").await?;
    // Meet bağlantısı çoğunlukla hemen gelir; gelmezse kısa aralıklarla sorulur.
    for delay in [500_u64, 1_000, 2_000, 3_000] {
        if let Some(created) = parse_google(&value)? {
            return Ok(created);
        }
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        let id = value["id"].as_str().unwrap_or_default().to_owned();
        let response = http
            .get(format!("{GOOGLE_EVENTS_URL}/{id}?conferenceDataVersion=1"))
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| DomainError::Network(format!("Google Takvim: {e}")))?;
        value = read_json(response, "Google Takvim").await?;
    }
    parse_google(&value)?.ok_or_else(|| DomainError::Network("Google Meet bağlantısı zamanında hazırlanmadı; takvimde etkinliğe bakın".into()))
}

/// Microsoft 365 takviminde Teams toplantısı oluşturur; Graph davetleri gönderir.
///
/// # Errors
/// Ağ, yetki veya sağlayıcı hatası.
pub async fn create_teams_meeting(http: &reqwest::Client, access_token: &str, request: &MeetingRequest) -> DomainResult<MeetingCreated> {
    let body = graph_body(request)?;
    let response = http
        .post(GRAPH_EVENTS_URL)
        .bearer_auth(access_token)
        .json(&body)
        .send()
        .await
        .map_err(|e| DomainError::Network(format!("Microsoft Graph: {e}")))?;
    parse_graph(&read_json(response, "Microsoft Graph").await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> MeetingRequest {
        MeetingRequest {
            subject: "  Haftalık  ".into(),
            start: 1_797_510_600_000,
            end: 1_797_512_400_000,
            attendees: vec![" a@x.com ".into(), "A@x.com".into(), String::new(), "<b@y.org>".into()],
            description: Some(" Gündem ".into()),
            location: Some(" ".into()),
        }
    }

    #[test]
    fn validation_trims_and_dedupes() {
        let r = request().validated().unwrap();
        assert_eq!(r.subject, "Haftalık");
        assert_eq!(r.attendees, vec!["a@x.com", "b@y.org"]);
        assert_eq!(r.description.as_deref(), Some("Gündem"));
        assert_eq!(r.location, None);
        let mut bad = request();
        bad.end = bad.start;
        assert!(bad.validated().is_err());
        let mut bad = request();
        bad.attendees = vec!["yok".into()];
        assert!(bad.validated().is_err());
    }

    #[test]
    fn google_body_requests_meet() {
        let r = request().validated().unwrap();
        let body = google_body(&r, "req-1").unwrap();
        assert_eq!(body["conferenceData"]["createRequest"]["conferenceSolutionKey"]["type"], "hangoutsMeet");
        assert_eq!(body["conferenceData"]["createRequest"]["requestId"], "req-1");
        assert_eq!(body["start"]["dateTime"], "2026-12-17T12:30:00Z");
        assert_eq!(body["attendees"][1]["email"], "b@y.org");
        assert!(body.get("location").is_none());
    }

    #[test]
    fn google_response_parsing() {
        let ok = json!({"id": "e1", "hangoutLink": "https://meet.google.com/abc-defg-hij", "htmlLink": "https://calendar.google.com/x", "iCalUID": "e1@google.com", "organizer": {"email": "deniz@example.com"}});
        let created = parse_google(&ok).unwrap().unwrap();
        assert_eq!(created.join_url, "https://meet.google.com/abc-defg-hij");
        assert_eq!(created.ical_uid.as_deref(), Some("e1@google.com"));
        let pending = json!({"id": "e1", "conferenceData": {"createRequest": {"status": {"statusCode": "pending"}}}});
        assert_eq!(parse_google(&pending).unwrap(), None);
        let entry = json!({"id": "e1", "conferenceData": {"createRequest": {"status": {"statusCode": "success"}}, "entryPoints": [{"entryPointType": "phone", "uri": "tel:+1"}, {"entryPointType": "video", "uri": "https://meet.google.com/x"}]}});
        assert_eq!(parse_google(&entry).unwrap().unwrap().join_url, "https://meet.google.com/x");
        let failed = json!({"id": "e1", "conferenceData": {"createRequest": {"status": {"statusCode": "failure"}}}});
        assert!(parse_google(&failed).is_err());
    }

    #[test]
    fn graph_body_and_response() {
        let r = request().validated().unwrap();
        let body = graph_body(&r).unwrap();
        assert_eq!(body["isOnlineMeeting"], true);
        assert_eq!(body["onlineMeetingProvider"], "teamsForBusiness");
        assert_eq!(body["start"]["dateTime"], "2026-12-17T12:30:00");
        assert_eq!(body["start"]["timeZone"], "UTC");
        assert_eq!(body["attendees"][0]["emailAddress"]["address"], "a@x.com");
        let ok = json!({"id": "AAMk", "webLink": "https://outlook.office365.com/x", "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/1"}, "iCalUId": "040000"});
        assert_eq!(parse_graph(&ok).unwrap().join_url, "https://teams.microsoft.com/l/meetup-join/1");
        assert!(parse_graph(&json!({"id": "AAMk", "onlineMeeting": null})).is_err());
    }

    #[test]
    fn error_message_extraction() {
        assert_eq!(error_message(br#"{"error":{"code":403,"message":"Calendar API has not been used"}}"#).as_deref(), Some("Calendar API has not been used"));
        assert_eq!(error_message(b"nope"), None);
    }
}
