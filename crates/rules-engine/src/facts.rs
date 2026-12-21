//! Değerlendirilen e-postanın görünümü.

use rustlook_core::ids::{AccountId, MessageId};
use rustlook_core::model::{EmailAddress, Importance};

/// Düz metin gövdenin durumu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyText {
    /// Gövde yerelde var (çağıran boyutu sınırlar; bkz. [`MailFacts::MAX_BODY_CHARS`]).
    Available(String),
    /// Yalnız başlıklar indirildi. `body` koşulu olan kurallar
    /// [`crate::Evaluation::NeedsBody`] döndürür.
    NotLoaded,
}

/// Kuralların gördüğü e-posta olguları. Değerlendirme yalnızca bu yapıya bakar:
/// zaman, ağ veya veritabanı okumaz, bu yüzden deterministiktir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailFacts {
    /// E-posta.
    pub message_id: MessageId,
    /// Hesap.
    pub account_id: AccountId,
    /// Gönderen.
    pub from: Option<EmailAddress>,
    /// `To`.
    pub to: Vec<EmailAddress>,
    /// `Cc`.
    pub cc: Vec<EmailAddress>,
    /// `Bcc` (yalnız giden postada bilinir).
    pub bcc: Vec<EmailAddress>,
    /// Konu.
    pub subject: String,
    /// Ham başlıklar (ad, çözülmüş değer); aynı ad birden çok kez olabilir.
    pub headers: Vec<(String, String)>,
    /// Gövde.
    pub body: BodyText,
    /// Boyut (bayt).
    pub size_bytes: u64,
    /// Ek var mı.
    pub has_attachments: bool,
    /// Önem.
    pub importance: Importance,
}

impl MailFacts {
    /// Gövde koşulları için önerilen üst sınır (karakter). Daha uzun gövdeler
    /// kesilerek verilmelidir; kural değerlendirmesi belleği şişirmez.
    pub const MAX_BODY_CHARS: usize = 256 * 1024;

    /// Boş olgularla başlar (testler ve kurucular için).
    #[must_use]
    pub fn new(message_id: MessageId, account_id: AccountId) -> Self {
        Self {
            message_id,
            account_id,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: String::new(),
            headers: Vec::new(),
            body: BodyText::NotLoaded,
            size_bytes: 0,
            has_attachments: false,
            importance: Importance::Normal,
        }
    }

    /// Adı verilen başlığın tüm değerleri (ad büyük/küçük harf duyarsız).
    pub fn header_values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers
            .iter()
            .filter(move |(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Ham iletinin başlık bölümünü `(ad, değer)` listesine çevirir: katlanmış
/// satırları birleştirir, boş satırda durur. Kodlanmış sözcükler (RFC 2047)
/// çözülmez; kural koşulları için ham değer yeterlidir. Geçersiz satırlar atlanır.
#[must_use]
pub fn parse_header_block(raw: &[u8]) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(raw);
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            break;
        }
        if line.starts_with([' ', '\t']) {
            if let Some((_, value)) = out.last_mut() {
                value.push(' ');
                value.push_str(line.trim());
            }
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim();
            if !name.is_empty() && name.bytes().all(|b| b.is_ascii_graphic()) {
                out.push((name.to_owned(), value.trim().to_owned()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_folded_headers_and_stops_at_body() {
        let raw = b"From: a@b.com\r\nSubject: uzun\r\n  konu\r\nList-Id: <x>\r\nbozuk satir\r\n\r\nGovde: degil\r\n";
        assert_eq!(
            parse_header_block(raw),
            vec![
                ("From".into(), "a@b.com".into()),
                ("Subject".into(), "uzun konu".into()),
                ("List-Id".into(), "<x>".into()),
            ]
        );
    }
}
