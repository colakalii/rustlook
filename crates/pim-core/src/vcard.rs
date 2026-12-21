//! RFC 6350 vCard içe/dışa aktarımı (2.1, 3.0 ve 4.0 okunur; 4.0 yazılır).
//!
//! Outlook'un dışa aktardığı vCard 2.1 dosyalarındaki `QUOTED-PRINTABLE`
//! kodlaması ve `CHARSET` parametresi (ör. `windows-1254`) çözülür. Fotoğraflar
//! ayrıştırılır ama burada saklanmaz: çağıran, base64 veriyi blob deposuna
//! akışla yazmalıdır ([`ParsedContact::photo_base64`]).

use crate::contentline::{ContentLine, LineLimits, LineWriter, escape, param_value, parse_lines, split_components};
use rustlook_core::model::{ContactEmail, ContactPhone, ContactRecord};
use rustlook_core::{DomainError, DomainResult};

/// Ayrıştırılmış kişi ve depoya yazılmayan ek veriler.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedContact {
    /// Kişi kaydı (kimlik ve adres defteri çağıran tarafından atanır).
    pub record: ContactRecord,
    /// Gömülü fotoğraf (base64; `PHOTO;ENCODING=b` veya `data:` URI).
    pub photo_base64: Option<String>,
    /// Kaynak vCard sürümü.
    pub version: String,
}

/// Ayrıştırma sonucu.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VcardImport {
    /// Kişiler.
    pub contacts: Vec<ParsedContact>,
    /// Atlanan kartlar ve düzeltmeler.
    pub warnings: Vec<String>,
}

/// En fazla kart sayısı.
pub const MAX_CARDS: usize = 100_000;

/// Bir veya birden çok vCard içeren metni ayrıştırır.
///
/// # Errors
/// Sözdizimi bozuksa veya sınırlar aşılırsa. Tek bir bozuk kart atlanır ve
/// uyarı olarak raporlanır.
pub fn parse_vcards(text: &str, limits: LineLimits) -> DomainResult<VcardImport> {
    let lines = parse_lines(text, limits)?;
    let mut import = VcardImport::default();
    let mut current: Option<Vec<ContentLine>> = None;
    for line in lines {
        match (line.name.as_str(), line.value.trim().to_ascii_uppercase().as_str()) {
            ("BEGIN", "VCARD") => {
                if current.is_some() {
                    return Err(DomainError::Validation("iç içe VCARD".into()));
                }
                current = Some(Vec::new());
            }
            ("END", "VCARD") => {
                let Some(card) = current.take() else {
                    return Err(DomainError::Validation("eşleşmeyen END:VCARD".into()));
                };
                if import.contacts.len() >= MAX_CARDS {
                    return Err(DomainError::Validation("çok fazla kişi kartı".into()));
                }
                match parse_card(&card) {
                    Ok(contact) => import.contacts.push(contact),
                    Err(e) => import.warnings.push(format!("kart atlandı: {e}")),
                }
            }
            _ => {
                if let Some(card) = current.as_mut() {
                    card.push(line);
                }
            }
        }
    }
    if current.is_some() {
        return Err(DomainError::Validation("kapanmamış VCARD".into()));
    }
    Ok(import)
}

/// vCard 2.1 değerini çözer (`QUOTED-PRINTABLE`, `CHARSET`), sonra TEXT kaçışlarını.
fn decoded(line: &ContentLine) -> String {
    if line.param("ENCODING").is_some_and(|e| e.eq_ignore_ascii_case("QUOTED-PRINTABLE")) {
        let bytes = quoted_printable(&line.value);
        let charset = line.param("CHARSET").unwrap_or("utf-8");
        let encoding = encoding_rs::Encoding::for_label(charset.as_bytes()).unwrap_or(encoding_rs::UTF_8);
        encoding.decode(&bytes).0.into_owned()
    } else {
        line.value.clone()
    }
}

fn quoted_printable(value: &str) -> Vec<u8> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'=' {
            let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
            if let Some(byte) = hex {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(b);
        i += 1;
    }
    out
}

fn text_of(line: &ContentLine) -> String {
    crate::contentline::unescape(&decoded(line)).trim().to_owned()
}

fn label(line: &ContentLine) -> Option<String> {
    const KNOWN: &[&str] = &["work", "home", "cell", "mobile", "fax", "pager", "voice", "other", "main"];
    line.param_values("TYPE")
        .iter()
        .flat_map(|v| v.split(','))
        .map(|t| t.trim().to_ascii_lowercase())
        .find(|t| KNOWN.contains(&t.as_str()) && t != "voice")
}

fn is_preferred(line: &ContentLine) -> bool {
    line.has_type("pref") || line.param("PREF").is_some_and(|p| p.trim() == "1")
}

fn parse_card(lines: &[ContentLine]) -> DomainResult<ParsedContact> {
    let mut contact = ParsedContact { version: "3.0".into(), ..ParsedContact::default() };
    let record = &mut contact.record;
    let mut formatted: Option<String> = None;
    for line in lines {
        match line.name.as_str() {
            "VERSION" => contact.version = line.value.trim().to_owned(),
            "FN" => formatted = Some(text_of(line)).filter(|t| !t.is_empty()),
            "N" => {
                let parts = split_components(&decoded(line));
                record.family_name = parts.first().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
                record.given_name = parts.get(1).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
            }
            "ORG" => record.company = split_components(&decoded(line)).into_iter().next().filter(|s| !s.trim().is_empty()),
            "TITLE" => record.job_title = Some(text_of(line)).filter(|t| !t.is_empty()),
            "NOTE" => record.notes = Some(text_of(line)).filter(|t| !t.is_empty()),
            "UID" => record.vcard_uid = Some(line.value.trim().to_owned()).filter(|t| !t.is_empty()),
            "BDAY" => record.birthday = normalize_birthday(&line.value),
            "EMAIL" => {
                let address = text_of(line);
                if address.contains('@') {
                    record.emails.push(ContactEmail { address, label: label(line), is_primary: is_preferred(line) });
                }
            }
            "TEL" => {
                let number = text_of(line);
                let number = number.strip_prefix("tel:").unwrap_or(&number).to_owned();
                if !number.is_empty() {
                    record.phones.push(ContactPhone { number, label: label(line) });
                }
            }
            "PHOTO" => contact.photo_base64 = photo(line),
            _ => {}
        }
    }
    if !record.emails.iter().any(|e| e.is_primary)
        && let Some(first) = record.emails.first_mut()
    {
        first.is_primary = true;
    }
    let display = formatted
        .or_else(|| {
            let joined = [record.given_name.as_deref(), record.family_name.as_deref()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            Some(joined).filter(|j| !j.is_empty())
        })
        .or_else(|| record.company.clone())
        .or_else(|| record.emails.first().map(|e| e.address.clone()));
    record.display_name = display.ok_or_else(|| DomainError::Validation("kartta ad (FN/N), kurum veya e-posta yok".into()))?;
    Ok(contact)
}

fn photo(line: &ContentLine) -> Option<String> {
    let value = line.value.trim();
    if let Some(data) = value.strip_prefix("data:") {
        return data.split_once(";base64,").map(|(_, b64)| b64.to_owned());
    }
    let encoded = line.param("ENCODING").is_some_and(|e| e.eq_ignore_ascii_case("b") || e.eq_ignore_ascii_case("BASE64"));
    encoded.then(|| value.to_owned())
}

/// `19800115`, `1980-01-15`, `--0115`, `--01-15` → `YYYY-MM-DD` / `--MM-DD`.
fn normalize_birthday(value: &str) -> Option<String> {
    let digits: String = value.trim().split('T').next().unwrap_or_default().chars().filter(char::is_ascii_digit).collect();
    let no_year = value.trim().starts_with("--");
    match (no_year, digits.len()) {
        (true, 4) => Some(format!("--{}-{}", digits.get(..2)?, digits.get(2..4)?)),
        (false, 8) => Some(format!("{}-{}-{}", digits.get(..4)?, digits.get(4..6)?, digits.get(6..8)?)),
        _ => None,
    }
}

/// Kişileri vCard 4.0 olarak yazar.
#[must_use]
pub fn write_vcards(contacts: &[ContactRecord]) -> String {
    let mut out = LineWriter::new();
    for c in contacts {
        out.raw("BEGIN:VCARD");
        out.raw("VERSION:4.0");
        out.raw(&format!("UID:{}", escape(c.vcard_uid.as_deref().unwrap_or(&format!("urn:uuid:{}", c.id.as_uuid())))));
        out.text("FN", &c.display_name);
        out.raw(&format!(
            "N:{};{};;;",
            escape(c.family_name.as_deref().unwrap_or_default()),
            escape(c.given_name.as_deref().unwrap_or_default())
        ));
        out.opt_text("ORG", c.company.as_deref());
        out.opt_text("TITLE", c.job_title.as_deref());
        if let Some(bday) = c.birthday.as_deref() {
            let value = match bday.strip_prefix("--") {
                Some(month_day) => format!("--{}", month_day.replace('-', "")),
                None => bday.replace('-', ""),
            };
            out.raw(&format!("BDAY:{}", escape(&value)));
        }
        for email in &c.emails {
            let mut params = String::new();
            if let Some(label) = email.label.as_deref() {
                params.push_str(&format!(";TYPE={}", param_value(label)));
            }
            if email.is_primary {
                params.push_str(";PREF=1");
            }
            out.raw(&format!("EMAIL{params}:{}", escape(&email.address)));
        }
        for phone in &c.phones {
            let params = phone.label.as_deref().map(|l| format!(";TYPE={}", param_value(l))).unwrap_or_default();
            out.raw(&format!("TEL{params};VALUE=uri:tel:{}", phone.number.replace(char::is_whitespace, "")));
        }
        out.opt_text("NOTE", c.notes.as_deref());
        out.raw("END:VCARD");
    }
    out.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_outlook_21_and_modern_cards() {
        let text = "BEGIN:VCARD\r\nVERSION:2.1\r\nN;CHARSET=windows-1254;ENCODING=QUOTED-PRINTABLE:Y=FDlmaz;Ay=FEe\r\nFN;CHARSET=windows-1254;ENCODING=QUOTED-PRINTABLE:Ay=FEe Y=FDlmaz\r\nORG;ENCODING=QUOTED-PRINTABLE;CHARSET=utf-8:Firma A.=\r\n=C5=9E.\r\nTEL;WORK;VOICE:+90 212 555 00 00\r\nTEL;CELL:+90 532 000 00 00\r\nEMAIL;PREF;INTERNET:ayse@firma.com.tr\r\nBDAY:19800115\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:4.0\r\nFN:Can Kaya\r\nEMAIL;TYPE=home:can@ornek.com\r\nBDAY:--0315\r\nPHOTO:data:image/png;base64,iVBORw0KGgo=\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:3.0\r\nNOTE:adsız\r\nEND:VCARD\r\n";
        let import = parse_vcards(text, LineLimits::default()).unwrap();
        assert_eq!(import.contacts.len(), 2);
        assert_eq!(import.warnings.len(), 1);
        let ayse = &import.contacts[0].record;
        assert_eq!(ayse.display_name, "Ayşe Yılmaz");
        assert_eq!(ayse.family_name.as_deref(), Some("Yılmaz"));
        assert_eq!(ayse.given_name.as_deref(), Some("Ayşe"));
        assert_eq!(ayse.birthday.as_deref(), Some("1980-01-15"));
        assert_eq!(ayse.company.as_deref(), Some("Firma A.Ş."));
        assert_eq!(ayse.phones.len(), 2);
        assert_eq!(ayse.phones[0].label.as_deref(), Some("work"));
        assert_eq!(ayse.phones[1].label.as_deref(), Some("cell"));
        assert!(ayse.emails[0].is_primary);
        let can = &import.contacts[1];
        assert_eq!(can.record.birthday.as_deref(), Some("--03-15"));
        assert_eq!(can.photo_base64.as_deref(), Some("iVBORw0KGgo="));
        assert!(can.record.emails[0].is_primary, "tek e-posta birincil sayılır");
    }

    #[test]
    fn writes_v4_and_round_trips() {
        let contact = ContactRecord {
            display_name: "Deniz; Veli, Can".into(),
            given_name: Some("Deniz".into()),
            family_name: Some("Veli".into()),
            company: Some("Ölçüm A.Ş.".into()),
            birthday: Some("1990-05-04".into()),
            emails: vec![ContactEmail { address: "deniz@ornek.com".into(), label: Some("work".into()), is_primary: true }],
            phones: vec![ContactPhone { number: "+90 555 111 22 33".into(), label: Some("cell".into()) }],
            notes: Some("satır 1\nsatır 2".into()),
            ..ContactRecord::default()
        };
        let text = write_vcards(std::slice::from_ref(&contact));
        assert!(text.contains("VERSION:4.0"));
        let back = parse_vcards(&text, LineLimits::default()).unwrap().contacts.remove(0).record;
        assert_eq!(back.display_name, contact.display_name);
        assert_eq!(back.company, contact.company);
        assert_eq!(back.birthday, contact.birthday);
        assert_eq!(back.notes, contact.notes);
        assert_eq!(back.emails, contact.emails);
        assert_eq!(back.phones[0].number, "+905551112233");
    }

    #[test]
    fn rejects_broken_structure() {
        assert!(parse_vcards("BEGIN:VCARD\nFN:a\n", LineLimits::default()).is_err());
        assert!(parse_vcards("END:VCARD\n", LineLimits::default()).is_err());
        assert!(parse_vcards("BEGIN:VCARD\nBEGIN:VCARD\n", LineLimits::default()).is_err());
    }
}
