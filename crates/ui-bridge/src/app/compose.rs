//! Uygulamanın ürettiği iletilerin MIME kurulumu.
//!
//! - [`itip_reply`]: davet yanıtı (`multipart/alternative`: metin +
//!   `text/calendar; method=REPLY`), RFC 6047.
//! - [`auto_reply`]: kural otomatik yanıtı; RFC 3834 `Auto-Submitted:
//!   auto-replied`, Exchange `X-Auto-Response-Suppress` ve kural işareti
//!   başlığıyla (döngü koruması).
//! - [`forward_frame`]: iletiyi ek olarak (`message/rfc822`) iletmek için
//!   çerçeve. Özgün ileti belleğe alınmaz: çerçevenin başı + blob akışı +
//!   sonu zincirlenir.

use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address;
use mail_builder::headers::content_type::ContentType;
use mail_builder::headers::raw::Raw;
use mail_builder::mime::MimePart;
use rustlook_core::ids::RuleId;
use rustlook_core::{DomainError, DomainResult};
use pim_core::itip::ItipResponse;
use rules_engine::planner::RULE_MARKER_HEADER;
use storage_sync::db::account_reads::MessageEnvelope;

/// Gönderen kimliği.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sender {
    /// Görünen ad.
    pub name: String,
    /// Adres.
    pub address: String,
}

impl Sender {
    fn address(&self) -> Address<'static> {
        Address::new_address(Some(self.name.clone()), self.address.clone())
    }

    /// İleti kimliğinin alan adı.
    fn domain(&self) -> &str {
        self.address.rsplit_once('@').map_or("localhost", |(_, d)| d)
    }
}

fn message_id(sender: &Sender) -> String {
    format!("{}@{}", uuid::Uuid::now_v7().simple(), sender.domain())
}

fn write(builder: MessageBuilder<'_>) -> DomainResult<Vec<u8>> {
    builder.write_to_vec().map_err(|e| DomainError::Integrity(format!("ileti yazılamadı: {e}")))
}

fn re(subject: &str, prefix: &str) -> String {
    let trimmed = subject.trim();
    let lower = trimmed.to_lowercase();
    if lower.starts_with(&prefix.to_lowercase()) { trimmed.to_owned() } else { format!("{prefix} {trimmed}") }
}

/// Davet yanıtı.
///
/// # Errors
/// Yazma hatası.
pub fn itip_reply(sender: &Sender, response: &ItipResponse, comment: Option<&str>, now_ms: i64) -> DomainResult<Vec<u8>> {
    let text = comment.map_or_else(|| response.subject.clone(), |c| format!("{}\r\n\r\n{c}", response.subject));
    let calendar = MimePart::new(
        ContentType::new("text/calendar").attribute("method", "REPLY").attribute("charset", "utf-8"),
        response.ics.clone(),
    );
    let builder = MessageBuilder::new()
        .from(sender.address())
        .to(response.to.clone())
        .subject(response.subject.clone())
        .date(now_ms.div_euclid(1000))
        .message_id(message_id(sender))
        .body(MimePart::new("multipart/alternative", vec![MimePart::new("text/plain", text), calendar]));
    write(builder)
}

/// Kural otomatik yanıtı.
///
/// # Errors
/// Yazma hatası.
pub fn auto_reply(sender: &Sender, original: &MessageEnvelope, to: &str, body: &str, rule: RuleId, now_ms: i64) -> DomainResult<Vec<u8>> {
    let mut builder = MessageBuilder::new()
        .from(sender.address())
        .to(to.to_owned())
        .subject(re(&original.subject, "Otomatik yanıt:"))
        .date(now_ms.div_euclid(1000))
        .message_id(message_id(sender))
        .header("Auto-Submitted", Raw::new("auto-replied"))
        .header("X-Auto-Response-Suppress", Raw::new("All"))
        .header(RULE_MARKER_HEADER, Raw::new(rule.to_string()))
        .text_body(body.to_owned());
    if let Some(parent) = original.message_id_header.clone() {
        let mut references: Vec<String> = original.in_reply_to.iter().cloned().collect();
        references.push(parent.clone());
        builder = builder.in_reply_to(parent).references(references);
    }
    write(builder)
}

/// Ek olarak iletme çerçevesi: `prefix` + özgün ham ileti + `suffix`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardFrame {
    /// Başlıklar, açıklama parçası ve ek parçasının başlığı.
    pub prefix: Vec<u8>,
    /// Kapanış sınırı.
    pub suffix: Vec<u8>,
}

/// Özgün iletinin yerine konan ve sonra bölünen yer tutucu.
const PLACEHOLDER: &str = "OUTLOOKRS-FORWARD-PLACEHOLDER-7f3a9c";

/// Kuralın ek olarak iletmesi için çerçeve.
///
/// # Errors
/// Yazma hatası.
pub fn forward_frame(sender: &Sender, original: &MessageEnvelope, to: &[String], rule: RuleId, now_ms: i64) -> DomainResult<ForwardFrame> {
    let from = original.from_address.as_deref().unwrap_or("?");
    let note = format!("Bu ileti bir kural tarafından otomatik olarak iletildi.\r\nKimden: {from}\r\nKonu: {}\r\n", original.subject);
    let attached = MimePart::new("message/rfc822", PLACEHOLDER).attachment("ileti.eml").transfer_encoding("8bit");
    let builder = MessageBuilder::new()
        .from(sender.address())
        .to(Address::new_list(to.iter().map(|a| Address::new_address(None::<String>, a.clone())).collect()))
        .subject(re(&original.subject, "İLT:"))
        .date(now_ms.div_euclid(1000))
        .message_id(message_id(sender))
        .header(RULE_MARKER_HEADER, Raw::new(rule.to_string()))
        .body(MimePart::new("multipart/mixed", vec![MimePart::new("text/plain", note), attached]));
    let full = write(builder)?;
    let token = PLACEHOLDER.as_bytes();
    let at = full
        .windows(token.len())
        .position(|w| w == token)
        .ok_or_else(|| DomainError::Integrity("iletme çerçevesi kurulamadı".into()))?;
    let (prefix, rest) = full.split_at(at);
    let suffix = rest.get(token.len()..).unwrap_or_default();
    Ok(ForwardFrame { prefix: prefix.to_vec(), suffix: suffix.to_vec() })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

    use super::*;
    use rustlook_core::ids::{AccountId, FolderId, MessageId};

    fn sender() -> Sender {
        Sender { name: "Deniz Kaya".into(), address: "deniz@ornek.com".into() }
    }

    fn original() -> MessageEnvelope {
        MessageEnvelope {
            id: MessageId::new(),
            account_id: AccountId::new(),
            folder_id: FolderId::new(),
            subject: "Fiyat teklifi".into(),
            from_name: Some("Müşteri".into()),
            from_address: Some("musteri@x.com".into()),
            message_id_header: Some("abc@x.com".into()),
            in_reply_to: Some("root@x.com".into()),
            sent_at: None,
            raw_blob: None,
            size_bytes: 0,
            body_text_blob: None,
            body_html_blob: None,
        }
    }

    #[test]
    fn auto_reply_has_loop_guards_and_threading() {
        let rule = RuleId::new();
        let raw = auto_reply(&sender(), &original(), "musteri@x.com", "Tatildeyim.", rule, 1_800_000_000_000).unwrap();
        let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
        assert_eq!(parsed.subject(), Some("Otomatik yanıt: Fiyat teklifi"));
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains("Auto-Submitted: auto-replied\r\n"), "{text}");
        assert!(text.contains(&format!("{RULE_MARKER_HEADER}: {rule}\r\n")));
        assert!(text.contains("In-Reply-To: <abc@x.com>"));
        assert!(text.contains("<root@x.com> <abc@x.com>"));
        assert!(parsed.body_text(0).unwrap().contains("Tatildeyim"));
    }

    #[test]
    fn forward_frame_wraps_original_without_loading_it() {
        let inner = b"From: musteri@x.com\r\nSubject: =?utf-8?q?Fiyat_teklifi?=\r\n\r\n\xc3\xbcr\xc3\xbcn listesi\r\n";
        let frame = forward_frame(&sender(), &original(), &["satis@ornek.com".into()], RuleId::new(), 1_800_000_000_000).unwrap();
        let mut whole = frame.prefix.clone();
        whole.extend_from_slice(inner);
        whole.extend_from_slice(&frame.suffix);
        let parsed = mail_parser::MessageParser::default().parse(&whole).unwrap();
        assert_eq!(parsed.subject(), Some("İLT: Fiyat teklifi"));
        assert_eq!(parsed.messages().len(), 2, "message/rfc822 eki olmalı");
        let attached = parsed.messages().nth(1).unwrap();
        assert_eq!(attached.subject(), Some("Fiyat teklifi"));
        assert!(attached.body_text(0).unwrap().contains("ürün listesi"));
    }
}
