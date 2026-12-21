//! PST öğelerini (`PstItem`) uygulama modeline çevirir.
//!
//! - [`kind`]: ileti sınıfına (`PidTagMessageClass`) göre öğe türü.
//! - [`mail`]: e-postayı RFC 5322 MIME iletisine çevirir; ileti sonra normal
//!   alım hattından (ayrıştırma, blob, dizin) geçer.
//! - [`distribution_list`]: dağıtım listesi üyeleri (tek seferlik + kişi bağlantısı).
//! - [`contact`], [`appointment`], [`task`]: kişi, randevu, görev ve not.
//!
//! Tüm dönüştürücüler yalnız [`PropBag`] okur; PST dosyası gerekmeden
//! sentetik verilerle test edilir.

pub mod appointment;
pub mod contact;
pub mod distlist;
pub mod mail;
pub mod task;

use super::body::{RtfBody, from_compressed_rtf};
use super::props::{PropBag, PropValue, decode_codepage};

pub use appointment::{PstAppointment, PstAttendee, appointment};
pub use contact::{PstContact, contact};
pub use distlist::{PstDistList, PstDistMember, distribution_list};
pub use mail::{PstMail, mail};
pub use task::{PstNote, PstTask, note, task};

/// `PidTagMessageClass`.
pub const TAG_MESSAGE_CLASS: u16 = 0x001A;
/// RTF açılımı için üst sınır.
const MAX_RTF_OUTPUT: usize = 32 * 1024 * 1024;

/// Öğe türü.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PstKind {
    /// E-posta, toplantı isteği/yanıtı, okundu/teslim raporu, gönderi.
    Mail,
    /// Kişi.
    Contact,
    /// Dağıtım listesi (kişi grubu olarak aktarılır).
    DistributionList,
    /// Randevu/toplantı.
    Appointment,
    /// Görev.
    Task,
    /// Yapışkan not.
    Note,
    /// Günlük vb. desteklenmeyen sınıflar.
    Other,
}

/// İleti sınıfından öğe türünü bulur (büyük/küçük harf duyarsız; sınıf yoksa e-posta).
#[must_use]
pub fn kind(props: &PropBag) -> PstKind {
    let class = props.text(TAG_MESSAGE_CLASS).unwrap_or("IPM.Note").to_ascii_uppercase();
    let is = |prefix: &str| class == prefix || class.starts_with(&format!("{prefix}."));
    if is("IPM.CONTACT") {
        PstKind::Contact
    } else if is("IPM.DISTLIST") {
        PstKind::DistributionList
    } else if is("IPM.APPOINTMENT") {
        PstKind::Appointment
    } else if is("IPM.TASK") {
        PstKind::Task
    } else if is("IPM.STICKYNOTE") {
        PstKind::Note
    } else if is("IPM.ACTIVITY") {
        PstKind::Other
    } else {
        PstKind::Mail
    }
}

/// Öğenin gövdeleri: (düz metin, HTML). HTML ve metin yoksa sıkıştırılmış RTF
/// açılır (gömülü HTML veya metin).
#[must_use]
pub fn bodies(props: &PropBag, codepage: u16) -> (Option<String>, Option<String>) {
    let text = props.text(0x1000).map(str::to_owned);
    let html = match props.get(0x1013) {
        Some(PropValue::Binary(bytes)) if !bytes.is_empty() => {
            let internet = props.int(0x3FDE).and_then(|cp| u16::try_from(cp).ok()).unwrap_or(codepage);
            let cp = if internet == 0 { codepage } else { internet };
            Some(decode_codepage(bytes, cp))
        }
        Some(PropValue::Text(t)) if !t.trim().is_empty() => Some(t.clone()),
        _ => None,
    };
    if text.is_some() || html.is_some() {
        return (text, html);
    }
    match props.binary(0x1009).map(|rtf| from_compressed_rtf(rtf, MAX_RTF_OUTPUT, codepage)) {
        Some(Ok(RtfBody::Html(h))) => (None, Some(h)),
        Some(Ok(RtfBody::Text(t))) if !t.trim().is_empty() => (Some(t), None),
        _ => (None, None),
    }
}

/// Düz metin gövde (HTML'den basit dönüşümle de olabilir).
#[must_use]
pub fn plain_body(props: &PropBag, codepage: u16) -> Option<String> {
    match bodies(props, codepage) {
        (Some(text), _) => Some(text),
        (None, Some(html)) => Some(html_to_text(&html)),
        (None, None) => None,
    }
}

/// Etiketleri atıp varlıkları çözen basit HTML → metin (notlar, açıklamalar için).
#[must_use]
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut in_tag = false;
    let mut tag = String::new();
    let mut skip_depth = 0_u32;
    for ch in html.chars() {
        match (in_tag, ch) {
            (false, '<') => {
                in_tag = true;
                tag.clear();
            }
            (true, '>') => {
                in_tag = false;
                let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
                let name = name.to_ascii_lowercase();
                let closing = tag.starts_with('/');
                if matches!(name.as_str(), "style" | "script" | "head") {
                    if closing {
                        skip_depth = skip_depth.saturating_sub(1);
                    } else {
                        skip_depth += 1;
                    }
                }
                if matches!(name.as_str(), "br" | "p" | "div" | "tr" | "li") && !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            (true, c) => tag.push(c),
            (false, c) if skip_depth == 0 => out.push(c),
            (false, _) => {}
        }
    }
    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    decoded.lines().map(str::trim_end).collect::<Vec<_>>().join("\n").trim().to_owned()
}

/// Bir adresin SMTP biçimi: önce SMTP özelliği, sonra adres türü `SMTP` ise
/// e-posta alanı. Exchange (`EX`) DN'leri için SMTP yoksa
/// `<cn>@exchange.invalid` üretilir (kişi yine tanınabilir kalır).
#[must_use]
pub fn smtp_address(bag: &PropBag, smtp_tag: u16, type_tag: u16, email_tag: u16) -> Option<String> {
    if let Some(smtp) = bag.text(smtp_tag).filter(|s| s.contains('@')) {
        return Some(smtp.trim().to_owned());
    }
    let email = bag.text(email_tag)?.trim();
    let kind = bag.text(type_tag).unwrap_or("SMTP");
    if email.contains('@') && !email.starts_with('/') {
        return Some(email.to_owned());
    }
    if kind.eq_ignore_ascii_case("EX") || email.starts_with('/') {
        let cn = email.rsplit("/cn=").next().or_else(|| email.rsplit("/CN=").next()).unwrap_or(email);
        let local: String = cn.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')).collect();
        if !local.is_empty() {
            return Some(format!("{}@exchange.invalid", local.to_ascii_lowercase()));
        }
    }
    None
}

/// Öğenin kategorileri.
#[must_use]
pub fn categories(props: &PropBag) -> Vec<String> {
    props.keywords()
}

/// Tarih değeri olarak saklanan zamandan (yerel gece yarısının UTC karşılığı)
/// takvim günü: ±12 saatlik dilimlerin hepsinde doğru güne düşer.
#[must_use]
pub fn date_of(ms: i64) -> Option<chrono::NaiveDate> {
    chrono::DateTime::from_timestamp_millis(ms.checked_add(12 * 3_600_000)?).map(|d| d.date_naive())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_by_class() {
        let mut bag = PropBag::new();
        assert_eq!(kind(&bag), PstKind::Mail);
        for (class, expected) in [
            ("IPM.Contact", PstKind::Contact),
            ("IPM.Appointment", PstKind::Appointment),
            ("IPM.Schedule.Meeting.Request", PstKind::Mail),
            ("IPM.Task", PstKind::Task),
            ("IPM.StickyNote", PstKind::Note),
            ("IPM.DistList", PstKind::DistributionList),
            ("IPM.Activity", PstKind::Other),
            ("IPM.Note.SMIME", PstKind::Mail),
            ("IPM.ContactX", PstKind::Mail),
        ] {
            bag.set(TAG_MESSAGE_CLASS, PropValue::Text(class.into()));
            assert_eq!(kind(&bag), expected, "{class}");
        }
    }

    #[test]
    fn exchange_dn_fallback_and_html_text() {
        let mut bag = PropBag::new();
        bag.set(0x0C1E, PropValue::Text("EX".into()))
            .set(0x0C1F, PropValue::Text("/o=Org/ou=Exchange/cn=Recipients/cn=ayse.yilmaz".into()));
        assert_eq!(smtp_address(&bag, 0x5D01, 0x0C1E, 0x0C1F).as_deref(), Some("ayse.yilmaz@exchange.invalid"));
        bag.set(0x5D01, PropValue::Text("ayse@ornek.com".into()));
        assert_eq!(smtp_address(&bag, 0x5D01, 0x0C1E, 0x0C1F).as_deref(), Some("ayse@ornek.com"));
        assert_eq!(html_to_text("<html><style>p{}</style><p>Merhaba&nbsp;<b>dünya</b></p><br>2 &lt; 3"), "Merhaba dünya\n2 < 3");
        assert_eq!(date_of(1_799_010_000_000).map(|d| d.to_string()).as_deref(), Some("2027-01-04"));
    }
}
