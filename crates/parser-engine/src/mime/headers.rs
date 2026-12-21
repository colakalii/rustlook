//! Başlık bloklarının ayrıştırılması (`mail-parser` ile).
//!
//! Akış ayrıştırıcı her parçanın başlık bloğunu (sınırlı boyutta) toplar ve buraya
//! verir; RFC 2047 kodlu kelimeler, RFC 2231 parametreleri, katlanmış satırlar ve
//! adres listeleri `mail-parser` tarafından çözülür.

use super::transfer::TransferEncoding;
use crate::cid::normalize_content_id;
use mail_parser::{AddressList, HeaderName, HeaderValue, Headers, MessageParser};
use rustlook_core::model::{EmailAddress, Importance};

/// `Content-Disposition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Disposition {
    /// Başlık yok.
    #[default]
    Unspecified,
    /// `inline`.
    Inline,
    /// `attachment`.
    Attachment,
}

/// Bir MIME parçasının içerikle ilgili başlıkları.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartHeaders {
    /// Küçük harf `tür/alt-tür` (ör. `text/plain`).
    pub content_type: String,
    /// `charset` parametresi.
    pub charset: Option<String>,
    /// `boundary` parametresi (multipart).
    pub boundary: Option<String>,
    /// Aktarım kodlaması.
    pub transfer_encoding: TransferEncoding,
    /// Yerleşim.
    pub disposition: Disposition,
    /// Dosya adı (`filename` veya `name`, RFC 2231/2047 çözülmüş).
    pub filename: Option<String>,
    /// Normalleştirilmiş Content-ID (açılı parantezsiz).
    pub content_id: Option<String>,
}

impl PartHeaders {
    /// `multipart/*` mi.
    #[must_use]
    pub fn is_multipart(&self) -> bool {
        self.content_type.starts_with("multipart/")
    }
}

/// Kök iletinin zarf başlıkları.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MessageHeaders {
    /// `Message-ID` (açılı parantezsiz).
    pub message_id: Option<String>,
    /// `In-Reply-To` içindeki ilk kimlik.
    pub in_reply_to: Option<String>,
    /// `References` kimlikleri, sırasıyla.
    pub references: Vec<String>,
    /// Çözülmüş konu.
    pub subject: String,
    /// `From` (ilk posta kutusu).
    pub from: Option<EmailAddress>,
    /// `Sender`.
    pub sender: Option<EmailAddress>,
    /// `To`.
    pub to: Vec<EmailAddress>,
    /// `Cc`.
    pub cc: Vec<EmailAddress>,
    /// `Bcc` (gönderilmiş öğelerde bulunur).
    pub bcc: Vec<EmailAddress>,
    /// `Reply-To`.
    pub reply_to: Vec<EmailAddress>,
    /// `Date` (epoch ms).
    pub date: Option<i64>,
    /// `Importance` / `X-Priority` / `Priority`.
    pub importance: Importance,
    /// `List-Unsubscribe` ham değeri.
    pub list_unsubscribe: Option<String>,
}

fn raw_text(headers: &Headers<'_>, name: HeaderName<'_>) -> Option<String> {
    let header = headers.get(name)?;
    let text = String::from_utf8_lossy(header.raw_value());
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

fn first_text(headers: &Headers<'_>, name: HeaderName<'_>) -> Option<String> {
    match headers.value(name.clone()) {
        Some(HeaderValue::Text(text)) => Some(text.to_owned()),
        Some(HeaderValue::TextList(list)) => list.first().map(str::to_owned),
        _ => raw_text(headers, name),
    }
}

fn addresses(list: Option<AddressList<'_>>) -> Vec<EmailAddress> {
    list.map(|list| {
        list.mailboxes()
            .filter_map(|mailbox| {
                let address = mailbox.address()?.trim();
                (!address.is_empty()).then(|| EmailAddress {
                    name: mailbox.name().map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned),
                    address: address.to_owned(),
                })
            })
            .collect()
    })
    .unwrap_or_default()
}

fn importance(headers: &Headers<'_>) -> Importance {
    if let Some(value) = raw_text(headers, HeaderName::Importance) {
        match value.to_ascii_lowercase().as_str() {
            "high" => return Importance::High,
            "low" => return Importance::Low,
            _ => {}
        }
    }
    for name in [HeaderName::XPriority, HeaderName::Priority] {
        if let Some(value) = raw_text(headers, name) {
            let lower = value.to_ascii_lowercase();
            match lower.chars().next() {
                Some('1' | '2') => return Importance::High,
                Some('4' | '5') => return Importance::Low,
                _ if lower.starts_with("urgent") => return Importance::High,
                _ if lower.starts_with("non-urgent") => return Importance::Low,
                _ => {}
            }
        }
    }
    Importance::Normal
}

/// Başlık bloğunu (boş satır dahil veya hariç) ayrıştırır.
///
/// `default_type`, `Content-Type` yoksa kullanılır (`multipart/digest` içinde
/// `message/rfc822`, aksi halde `text/plain`). `root` ise zarf başlıkları da döner.
pub(crate) fn parse_header_block(
    block: &[u8],
    default_type: &str,
    root: bool,
) -> (PartHeaders, Option<MessageHeaders>) {
    let mut owned;
    let raw: &[u8] = if block.ends_with(b"\n\n") || block.ends_with(b"\r\n\r\n") {
        block
    } else {
        owned = block.to_vec();
        owned.extend_from_slice(b"\r\n\r\n");
        &owned
    };
    let Some(message) = MessageParser::new().parse_headers(raw) else {
        return (default_part(default_type), root.then(MessageHeaders::default));
    };
    let headers = message.headers();

    let mut part = default_part(default_type);
    if let Some(ct) = message.content_type() {
        let ctype = ct.ctype().trim().to_ascii_lowercase();
        if let Some(subtype) = ct.subtype() {
            part.content_type = format!("{ctype}/{}", subtype.trim().to_ascii_lowercase());
        } else if !ctype.is_empty() {
            // `Content-Type: text` gibi eksik değerler: RFC 2045 varsayılanı.
            part.content_type = if ctype == "text" { "text/plain".into() } else { "application/octet-stream".into() };
        }
        part.charset = ct.attribute("charset").map(str::to_owned);
        part.boundary = ct.attribute("boundary").map(str::to_owned).filter(|b| !b.is_empty());
    }
    if let Some(disposition) = message.content_disposition() {
        part.disposition = match disposition.ctype().to_ascii_lowercase().as_str() {
            "inline" => Disposition::Inline,
            "attachment" => Disposition::Attachment,
            _ => Disposition::Unspecified,
        };
    }
    part.filename = message.attachment_name().map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned);
    part.transfer_encoding = raw_text(&headers, HeaderName::ContentTransferEncoding)
        .map(|v| TransferEncoding::from_header(&v))
        .unwrap_or_default();
    part.content_id = first_text(&headers, HeaderName::ContentId).and_then(|id| normalize_content_id(&id));

    let envelope = root.then(|| MessageHeaders {
        message_id: message.message_id().and_then(normalize_content_id),
        in_reply_to: message.in_reply_to().and_then(|l| l.first().and_then(normalize_content_id)),
        references: message
            .references()
            .map(|l| l.iter().filter_map(normalize_content_id).collect())
            .unwrap_or_default(),
        subject: message.subject().map(str::trim).unwrap_or_default().to_owned(),
        from: addresses(message.from()).into_iter().next(),
        sender: addresses(message.sender()).into_iter().next(),
        to: addresses(message.to()),
        cc: addresses(message.cc()),
        bcc: addresses(message.bcc()),
        reply_to: addresses(message.reply_to()),
        date: message.date().filter(|d| d.is_valid()).map(|d| d.to_timestamp().saturating_mul(1000)),
        importance: importance(&headers),
        list_unsubscribe: raw_text(&headers, HeaderName::ListUnsubscribe),
    });
    (part, envelope)
}

fn default_part(default_type: &str) -> PartHeaders {
    PartHeaders {
        content_type: default_type.to_owned(),
        charset: None,
        boundary: None,
        transfer_encoding: TransferEncoding::Identity,
        disposition: Disposition::Unspecified,
        filename: None,
        content_id: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_envelope_and_encoded_words() {
        let block = concat!(
            "Message-ID: <abc@ornek.com>\r\n",
            "In-Reply-To: <parent@ornek.com>\r\n",
            "References: <root@ornek.com>\r\n <parent@ornek.com>\r\n",
            "Subject: =?UTF-8?Q?G=C3=BCnayd=C4=B1n_?=\r\n =?ISO-8859-9?Q?toplant=FD?=\r\n",
            "From: =?UTF-8?Q?Ay=C5=9Fe_Y=C4=B1lmaz?= <ayse@ornek.com>\r\n",
            "To: deniz@ornek.com, \"Veli\" <veli@ornek.com>\r\n",
            "Date: Mon, 14 Dec 2026 10:00:00 +0300\r\n",
            "X-Priority: 1 (Highest)\r\n",
            "Content-Type: multipart/mixed; boundary=\"b1\"\r\n",
            "\r\n"
        );
        let (part, envelope) = parse_header_block(block.as_bytes(), "text/plain", true);
        let envelope = envelope.unwrap_or_default();
        assert_eq!(envelope.message_id.as_deref(), Some("abc@ornek.com"));
        assert_eq!(envelope.in_reply_to.as_deref(), Some("parent@ornek.com"));
        assert_eq!(envelope.references, vec!["root@ornek.com", "parent@ornek.com"]);
        assert_eq!(envelope.subject, "Günaydın toplantı");
        let from = envelope.from.unwrap_or_else(|| EmailAddress { name: None, address: String::new() });
        assert_eq!(from.name.as_deref(), Some("Ayşe Yılmaz"));
        assert_eq!(envelope.to.len(), 2);
        assert_eq!(envelope.date, Some(1_797_231_600_000));
        assert_eq!(envelope.importance, Importance::High);
        assert!(part.is_multipart());
        assert_eq!(part.boundary.as_deref(), Some("b1"));
    }

    #[test]
    fn parses_part_headers_with_rfc2231_filename() {
        let block = concat!(
            "Content-Type: application/pdf; name=\"x.pdf\"\r\n",
            "Content-Disposition: attachment;\r\n filename*=UTF-8''%C3%B6deme%20plan%C4%B1.pdf\r\n",
            "Content-Transfer-Encoding: Base64\r\n",
            "Content-ID: <ek1@ornek>\r\n",
        );
        let (part, envelope) = parse_header_block(block.as_bytes(), "text/plain", false);
        assert!(envelope.is_none());
        assert_eq!(part.content_type, "application/pdf");
        assert_eq!(part.disposition, Disposition::Attachment);
        assert_eq!(part.filename.as_deref(), Some("ödeme planı.pdf"));
        assert_eq!(part.transfer_encoding, TransferEncoding::Base64);
        assert_eq!(part.content_id.as_deref(), Some("ek1@ornek"));
    }

    #[test]
    fn missing_content_type_uses_default() {
        let (part, _) = parse_header_block(b"Subject: x\r\n", "message/rfc822", false);
        assert_eq!(part.content_type, "message/rfc822");
    }
}

/// Yalnız başlıklardan (ör. POP3 `TOP n 0`) `Date` değerini okur (epoch ms).
/// Geçersiz veya eksik tarihte `None`.
#[must_use]
pub fn header_date(raw_headers: &[u8]) -> Option<i64> {
    MessageParser::default()
        .parse_headers(raw_headers)
        .and_then(|message| message.date().filter(|d| d.is_valid()).map(|d| d.to_timestamp().saturating_mul(1000)))
}

#[cfg(test)]
mod header_date_tests {
    use super::header_date;

    #[test]
    fn reads_folded_and_missing_dates() {
        let raw = b"Subject: x\r\nDate: Mon,\r\n 01 Dec 2025 10:00:00 +0300\r\nFrom: a@b\r\n\r\n";
        assert_eq!(header_date(raw), Some(1_764_572_400_000));
        assert_eq!(header_date(b"Subject: x\r\n\r\n"), None);
        assert_eq!(header_date(b"Date: dun\r\n\r\n"), None);
    }
}
