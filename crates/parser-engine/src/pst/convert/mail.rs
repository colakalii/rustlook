//! PST e-postası → RFC 5322 MIME iletisi.
//!
//! Alınmış iletilerde özgün başlık bloğu (`PidTagTransportMessageHeaders`)
//! korunur (Received, DKIM, List-* …); yalnız `Content-*` ve `MIME-Version`
//! başlıkları yeniden üretilen gövdeye göre yazılır. Gönderilmiş/taslak
//! iletilerde başlıklar MAPI özelliklerinden kurulur.

use super::super::props::PropBag;
use super::super::{PstAttachment, PstAttachmentData, PstItem};
use super::{bodies, smtp_address};
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address;
use mail_builder::headers::date::Date;
use mail_builder::headers::raw::Raw;
use mail_builder::mime::MimePart;
use rustlook_core::model::{Importance, MessageFlags};

/// Dönüştürülmüş e-posta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PstMail {
    /// MIME iletisi.
    pub mime: Vec<u8>,
    /// Bayraklar (okundu, bayraklı, yanıtlandı, iletildi, taslak).
    pub flags: MessageFlags,
    /// Alınma zamanı (`PidTagMessageDeliveryTime`).
    pub received_at: Option<i64>,
    /// Önem.
    pub importance: Importance,
    /// Kategoriler (`Keywords`).
    pub categories: Vec<String>,
    /// Atlanan ekler vb.
    pub warnings: Vec<String>,
}

const MSGFLAG_READ: i64 = 0x1;
const MSGFLAG_UNSENT: i64 = 0x8;
const EMBED_DEPTH: u8 = 3;

/// E-postayı MIME'a çevirir. `fallback_message_id` (köşeli parantezsiz),
/// `Message-ID` olmayan iletilere verilir; yeniden içe aktarımda aynı kalması
/// için deterministik olmalıdır.
#[must_use]
pub fn mail(item: &PstItem, codepage: u16, fallback_message_id: &str) -> PstMail {
    let mut warnings = Vec::new();
    let mime = build(item, codepage, fallback_message_id, 0, &mut warnings);
    let props = &item.props;
    let message_flags = props.int(0x0E07).unwrap_or(MSGFLAG_READ);
    let verb = props.int(0x1081).unwrap_or(0);
    let flags = MessageFlags {
        read: message_flags & MSGFLAG_READ != 0,
        flagged: props.int(0x1090) == Some(2),
        answered: matches!(verb, 102 | 103),
        forwarded: verb == 104,
        draft: message_flags & MSGFLAG_UNSENT != 0,
    };
    let importance = match props.int(0x0017) {
        Some(0) => Importance::Low,
        Some(2) => Importance::High,
        _ => Importance::Normal,
    };
    PstMail { mime, flags, received_at: props.time(0x0E06), importance, categories: super::categories(props), warnings }
}

fn build(item: &PstItem, codepage: u16, fallback_id: &str, depth: u8, warnings: &mut Vec<String>) -> Vec<u8> {
    let body = body_tree(item, codepage, fallback_id, depth, warnings);
    let props = &item.props;
    if let Some(original) = props.text(0x007D).filter(|h| h.contains(':')) {
        let mut out = filtered_headers(original).into_bytes();
        out.extend_from_slice(b"MIME-Version: 1.0\r\n");
        let mut rest = Vec::new();
        body.write_part(&mut rest);
        out.extend_from_slice(&rest);
        return out;
    }
    let mut builder = MessageBuilder::new();
    let from = person(props, (0x0042, 0x5D02, 0x0064, 0x0065)).or_else(|| person(props, (0x0C1A, 0x5D01, 0x0C1E, 0x0C1F)));
    let sender = person(props, (0x0C1A, 0x5D01, 0x0C1E, 0x0C1F));
    if let Some(from) = from.clone() {
        builder = builder.from(from);
    }
    if let (Some(from), Some(sender)) = (from, sender)
        && from != sender
    {
        builder = builder.sender(sender);
    }
    for (kind, header) in [(1, "To"), (2, "Cc"), (3, "Bcc")] {
        let list: Vec<Address<'static>> = item
            .recipients
            .iter()
            .filter(|r| r.int(0x0C15).unwrap_or(1) & 0x0F == kind)
            .filter_map(|r| person(r, (0x3001, 0x39FE, 0x3002, 0x3003)))
            .collect();
        if !list.is_empty() {
            builder = builder.header(header, Address::new_list(list));
        }
    }
    builder = builder.subject(props.text(0x0037).unwrap_or_default().to_owned());
    if let Some(date) = props.time(0x0039).or_else(|| props.time(0x0E06)).or_else(|| props.time(0x3007)) {
        builder = builder.date(Date::new(date.div_euclid(1000)));
    }
    let message_id = props.text(0x1035).map(strip_brackets).filter(|s| !s.is_empty()).unwrap_or(fallback_id).to_owned();
    builder = builder.message_id(message_id);
    if let Some(parent) = props.text(0x1042).map(strip_brackets).filter(|s| !s.is_empty()) {
        builder = builder.in_reply_to(parent.to_owned());
    }
    let references: Vec<String> = props.text(0x1039).unwrap_or_default().split_whitespace().map(|r| strip_brackets(r).to_owned()).collect();
    if !references.is_empty() {
        builder = builder.references(references);
    }
    match props.int(0x0017) {
        Some(0) => builder = builder.header("Importance", Raw::new("low")).header("X-Priority", Raw::new("5")),
        Some(2) => builder = builder.header("Importance", Raw::new("high")).header("X-Priority", Raw::new("1")),
        _ => {}
    }
    builder.body(body).write_to_vec().unwrap_or_default()
}

/// (ad, SMTP, adres türü, e-posta) etiketlerinden adres.
fn person(bag: &PropBag, tags: (u16, u16, u16, u16)) -> Option<Address<'static>> {
    let (name_tag, smtp_tag, type_tag, email_tag) = tags;
    let address = smtp_address(bag, smtp_tag, type_tag, email_tag)?;
    let name = bag.text(name_tag).map(str::trim).filter(|n| !n.is_empty() && *n != address).map(str::to_owned);
    Some(Address::new_address(name, address))
}

fn strip_brackets(id: &str) -> &str {
    id.trim().trim_start_matches('<').trim_end_matches('>')
}

/// Özgün başlıklardan gövdeye bağlı olanları atar; satır sonlarını CRLF yapar.
fn filtered_headers(original: &str) -> String {
    let mut out = String::with_capacity(original.len());
    let mut skipping = false;
    for line in original.lines() {
        if line.trim().is_empty() {
            break;
        }
        if line.starts_with([' ', '\t']) {
            if !skipping {
                out.push_str(line);
                out.push_str("\r\n");
            }
            continue;
        }
        let name = line.split(':').next().unwrap_or_default().trim().to_ascii_lowercase();
        skipping = name.starts_with("content-") || name == "mime-version" || !line.contains(':');
        if !skipping {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    out
}

fn body_tree(item: &PstItem, codepage: u16, fallback_id: &str, depth: u8, warnings: &mut Vec<String>) -> MimePart<'static> {
    let (text, html) = bodies(&item.props, codepage);
    let main = match (text, html) {
        (Some(text), Some(html)) => MimePart::new(
            "multipart/alternative",
            vec![MimePart::new("text/plain", text), MimePart::new("text/html", html)],
        ),
        (None, Some(html)) => MimePart::new("text/html", html),
        (Some(text), None) => MimePart::new("text/plain", text),
        (None, None) => MimePart::new("text/plain", String::new()),
    };
    let mut parts = vec![main];
    for (index, attachment) in item.attachments.iter().enumerate() {
        if let Some(part) = attachment_part(attachment, index, codepage, fallback_id, depth, warnings) {
            parts.push(part);
        }
    }
    if parts.len() == 1 {
        parts.pop().unwrap_or_else(|| MimePart::new("text/plain", String::new()))
    } else {
        MimePart::new("multipart/mixed", parts)
    }
}

fn attachment_part(
    attachment: &PstAttachment,
    index: usize,
    codepage: u16,
    fallback_id: &str,
    depth: u8,
    warnings: &mut Vec<String>,
) -> Option<MimePart<'static>> {
    let props = &attachment.props;
    let filename = props
        .text(0x3707)
        .or_else(|| props.text(0x3704))
        .or_else(|| props.text(0x3001))
        .map_or_else(|| format!("ek-{}", index + 1), str::to_owned);
    match &attachment.data {
        PstAttachmentData::Bytes(bytes) => {
            let content_type = props.text(0x370E).map_or_else(|| guess_type(&filename).to_owned(), str::to_owned);
            let part = MimePart::new(content_type, bytes.clone());
            let content_id = props.text(0x3712).map(strip_brackets).filter(|c| !c.is_empty());
            let flags = props.int(0x3714).unwrap_or(0);
            let hidden = props.bool(0x7FFE).unwrap_or(false);
            Some(match content_id {
                Some(cid) if hidden || flags & 0x4 != 0 => part.inline().cid(cid.to_owned()),
                Some(cid) => part.attachment(filename).cid(cid.to_owned()),
                None => part.attachment(filename),
            })
        }
        PstAttachmentData::Embedded(inner) if depth < EMBED_DEPTH => {
            let inner_id = format!("{index}.{fallback_id}");
            let bytes = build(inner, codepage, &inner_id, depth + 1, warnings);
            let subject = inner.props.text(0x0037).unwrap_or("ileti");
            let name = if filename.starts_with("ek-") { format!("{}.eml", sanitize(subject)) } else { filename };
            Some(MimePart::new("message/rfc822", bytes).attachment(name))
        }
        PstAttachmentData::Embedded(_) => {
            warnings.push(format!("{filename}: çok derin iç içe ileti atlandı"));
            None
        }
        PstAttachmentData::TooLarge(size) => {
            warnings.push(format!("{filename}: {size} baytlık ek sınırı aştığı için aktarılmadı"));
            None
        }
        PstAttachmentData::None => None,
    }
}

fn sanitize(name: &str) -> String {
    let cleaned: String = name.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() { "ileti".to_owned() } else { trimmed.chars().take(120).collect() }
}

/// Uzantıdan yaygın MIME türü.
#[must_use]
pub fn guess_type(filename: &str) -> &'static str {
    let ext = filename.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "txt" => "text/plain",
        "htm" | "html" => "text/html",
        "csv" => "text/csv",
        "ics" => "text/calendar",
        "vcf" => "text/vcard",
        "eml" => "message/rfc822",
        "zip" => "application/zip",
        "doc" => "application/msword",
        "xls" => "application/vnd.ms-excel",
        "ppt" => "application/vnd.ms-powerpoint",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pst::props::PropValue;

    fn text(s: &str) -> PropValue {
        PropValue::Text(s.into())
    }

    #[test]
    fn sent_mail_with_attachment_and_flags() {
        let mut props = PropBag::new();
        props
            .set(0x0037, text("Teklif ğüşiöç"))
            .set(0x1000, text("Merhaba"))
            .set(0x0042, text("Deniz Veli"))
            .set(0x0064, text("SMTP"))
            .set(0x0065, text("deniz@ornek.com"))
            .set(0x0039, PropValue::Time(1_799_042_400_000))
            .set(0x0E07, PropValue::Int(1))
            .set(0x1090, PropValue::Int(2))
            .set(0x1081, PropValue::Int(103))
            .set(0x0017, PropValue::Int(2));
        let mut to = PropBag::new();
        to.set(0x0C15, PropValue::Int(1)).set(0x3001, text("Ayşe")).set(0x39FE, text("ayse@ornek.com"));
        let mut cc = PropBag::new();
        cc.set(0x0C15, PropValue::Int(2)).set(0x3003, text("can@ornek.com")).set(0x3002, text("SMTP"));
        let mut att = PropBag::new();
        att.set(0x3707, text("rapor.pdf"));
        let item = PstItem {
            folder: 1,
            key: 2,
            props,
            recipients: vec![to, cc],
            attachments: vec![PstAttachment { props: att, data: PstAttachmentData::Bytes(b"%PDF-1.4".to_vec()) }],
        };
        let out = mail(&item, 1254, "pst-1-2@import.invalid");
        let mime = String::from_utf8_lossy(&out.mime);
        assert!(mime.contains("Message-ID: <pst-1-2@import.invalid>"), "{mime}");
        assert!(mime.contains("To: \"Ayşe\" <ayse@ornek.com>") || mime.contains("ayse@ornek.com"), "{mime}");
        assert!(mime.contains("Cc: <can@ornek.com>") || mime.contains("can@ornek.com"));
        assert!(mime.contains("multipart/mixed"));
        assert!(mime.contains("application/pdf"));
        assert!(mime.contains("Importance: high"));
        assert!(out.flags.read && out.flags.flagged && out.flags.answered && !out.flags.draft);
        assert_eq!(out.importance, Importance::High);

        let parsed = mail_parser::MessageParser::default().parse(&out.mime).map(|m| (m.subject().map(str::to_owned), m.attachments().count()));
        assert_eq!(parsed, Some((Some("Teklif ğüşiöç".to_owned()), 1)));
    }

    #[test]
    fn received_mail_keeps_transport_headers() {
        let mut props = PropBag::new();
        props
            .set(0x007D, text("Received: from mx\n  by local\nFrom: x@y.com\nContent-Type: text/plain; charset=us-ascii\nSubject: Eski\nMIME-Version: 1.0\n"))
            .set(0x1013, PropValue::Binary(b"<p>Merhaba</p>".to_vec()))
            .set(0x3FDE, PropValue::Int(65001));
        let mut embedded = PropBag::new();
        embedded.set(0x0037, text("İç ileti")).set(0x1000, text("iç gövde"));
        let item = PstItem {
            folder: 1,
            key: 3,
            props,
            recipients: Vec::new(),
            attachments: vec![PstAttachment {
                props: PropBag::new(),
                data: PstAttachmentData::Embedded(Box::new(PstItem {
                    folder: 1,
                    key: 3,
                    props: embedded,
                    recipients: Vec::new(),
                    attachments: Vec::new(),
                })),
            }],
        };
        let out = mail(&item, 1254, "x@import.invalid");
        let mime = String::from_utf8_lossy(&out.mime);
        assert!(mime.starts_with("Received: from mx\r\n  by local\r\nFrom: x@y.com\r\nSubject: Eski\r\nMIME-Version: 1.0\r\n"), "{mime}");
        assert!(!mime.contains("us-ascii"));
        assert!(mime.contains("message/rfc822"));
        assert!(mime.contains("text/html"));
        let message = mail_parser::MessageParser::default().parse(&out.mime);
        assert_eq!(message.as_ref().and_then(|m| m.subject()), Some("Eski"));
        assert_eq!(message.as_ref().map(|m| m.attachments().count()), Some(1));
    }
}
