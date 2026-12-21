//! EWS `GetUserAvailability` ile uzak uygunluk (Exchange 2010+).
//!
//! İstek saat dilimi UTC (sapma 0) gönderilir; sunucu dönemleri aynı dilimde,
//! saat dilimi eki olmadan döndürür.

use super::client::EwsClient;
use super::soap::{Element, escape};
use crate::availability::{AttendeeAvailability, AvailabilityService, AvailabilityWindow, BusyStatus, format_utc, parse_utc};
use rustlook_core::{DomainError, DomainResult};

/// Exchange'in tek istekte kabul ettiği en fazla posta kutusu.
pub const MAILBOXES_PER_REQUEST: usize = 100;

const UTC_ZONE: &str = "<t:TimeZone><t:Bias>0</t:Bias>\
<t:StandardTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>1</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:StandardTime>\
<t:DaylightTime><t:Bias>0</t:Bias><t:Time>00:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>1</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:DaylightTime>\
</t:TimeZone>";

pub(super) fn request(addresses: &[String], from_ms: i64, to_ms: i64) -> DomainResult<String> {
    let (from, to) = match (format_utc(from_ms), format_utc(to_ms)) {
        (Some(from), Some(to)) => (from, to),
        _ => return Err(DomainError::Validation("geçersiz zaman".into())),
    };
    let mailboxes: String = addresses
        .iter()
        .map(|a| {
            format!(
                "<t:MailboxData><t:Email><t:Address>{}</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType>\
                 <t:ExcludeConflicts>false</t:ExcludeConflicts></t:MailboxData>",
                escape(a)
            )
        })
        .collect();
    Ok(format!(
        "<m:GetUserAvailabilityRequest>{UTC_ZONE}<m:MailboxDataArray>{mailboxes}</m:MailboxDataArray>\
         <t:FreeBusyViewOptions><t:TimeWindow><t:StartTime>{from}</t:StartTime><t:EndTime>{to}</t:EndTime></t:TimeWindow>\
         <t:MergedFreeBusyIntervalInMinutes>30</t:MergedFreeBusyIntervalInMinutes><t:RequestedView>FreeBusy</t:RequestedView>\
         </t:FreeBusyViewOptions></m:GetUserAvailabilityRequest>"
    ))
}

pub(super) fn parse(root: &Element, addresses: &[String]) -> DomainResult<Vec<AttendeeAvailability>> {
    if let Some(fault) = root.find("Fault") {
        let message = fault.child_text("faultstring").unwrap_or("SOAP hatası");
        return Err(DomainError::Validation(format!("EWS uygunluk: {message}")));
    }
    let array = root.find("FreeBusyResponseArray").ok_or_else(|| DomainError::Integrity("EWS uygunluk yanıtı: dizi yok".into()))?;
    let responses: Vec<&Element> = array.children.iter().filter(|c| c.name == "FreeBusyResponse").collect();
    Ok(addresses
        .iter()
        .enumerate()
        .map(|(index, address)| {
            let Some(response) = responses.get(index) else {
                return AttendeeAvailability { address: address.clone(), busy: Vec::new(), error: Some("yanıtta yok".into()) };
            };
            let message = response.child("ResponseMessage");
            if message.and_then(|m| m.attr("ResponseClass")) == Some("Error") {
                let text = message.and_then(|m| m.child_text("MessageText")).unwrap_or("bilinmeyen hata");
                return AttendeeAvailability { address: address.clone(), busy: Vec::new(), error: Some(text.to_owned()) };
            }
            let busy = response
                .path(&["FreeBusyView", "CalendarEventArray"])
                .map(|events| {
                    events
                        .children
                        .iter()
                        .filter_map(|event| {
                            let status = BusyStatus::parse(event.child_text("BusyType").unwrap_or("Busy"));
                            let start_ms = parse_utc(event.child_text("StartTime")?)?;
                            let end_ms = parse_utc(event.child_text("EndTime")?)?;
                            (status != BusyStatus::Free && end_ms > start_ms).then_some(AvailabilityWindow { start_ms, end_ms, status })
                        })
                        .collect()
                })
                .unwrap_or_default();
            AttendeeAvailability { address: address.clone(), busy, error: None }
        })
        .collect())
}

#[async_trait::async_trait]
impl AvailabilityService for EwsClient {
    async fn availability(&self, addresses: &[String], from_ms: i64, to_ms: i64) -> DomainResult<Vec<AttendeeAvailability>> {
        let mut out = Vec::with_capacity(addresses.len());
        for chunk in addresses.chunks(MAILBOXES_PER_REQUEST) {
            let root = self.call_dom("GetUserAvailability", &request(chunk, from_ms, to_ms)?).await?;
            out.extend(parse(&root, chunk)?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]

    use super::*;

    #[test]
    fn parses_events_and_per_mailbox_errors() {
        let xml = r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body>
<GetUserAvailabilityResponse xmlns="http://schemas.microsoft.com/exchange/services/2006/messages">
<FreeBusyResponseArray>
<FreeBusyResponse><ResponseMessage ResponseClass="Success"><ResponseCode>NoError</ResponseCode></ResponseMessage>
<FreeBusyView><FreeBusyViewType xmlns="http://schemas.microsoft.com/exchange/services/2006/types">FreeBusy</FreeBusyViewType>
<CalendarEventArray xmlns="http://schemas.microsoft.com/exchange/services/2006/types">
<CalendarEvent><StartTime>2026-12-15T09:00:00</StartTime><EndTime>2026-12-15T10:00:00</EndTime><BusyType>Busy</BusyType></CalendarEvent>
<CalendarEvent><StartTime>2026-12-15T12:00:00</StartTime><EndTime>2026-12-15T13:00:00</EndTime><BusyType>Free</BusyType></CalendarEvent>
<CalendarEvent><StartTime>2026-12-15T14:00:00</StartTime><EndTime>2026-12-15T15:00:00</EndTime><BusyType>OOF</BusyType></CalendarEvent>
</CalendarEventArray></FreeBusyView></FreeBusyResponse>
<FreeBusyResponse><ResponseMessage ResponseClass="Error"><MessageText>Mailbox not found</MessageText><ResponseCode>ErrorMailRecipientNotFound</ResponseCode></ResponseMessage></FreeBusyResponse>
</FreeBusyResponseArray></GetUserAvailabilityResponse></s:Body></s:Envelope>"#;
        let root = super::super::soap::parse(xml).unwrap();
        let result = parse(&root, &["a@x.com".into(), "b@x.com".into()]).unwrap();
        assert_eq!(result[0].busy.len(), 2);
        assert_eq!(result[0].busy[0].start_ms, 1_797_325_200_000);
        assert_eq!(result[0].busy[1].status, BusyStatus::OutOfOffice);
        assert_eq!(result[1].error.as_deref(), Some("Mailbox not found"));
        let body = request(&["a&b@x.com".into()], 0, 3_600_000).unwrap();
        assert!(body.contains("a&amp;b@x.com") && body.contains("<t:StartTime>1970-01-01T00:00:00</t:StartTime>"));
    }
}
