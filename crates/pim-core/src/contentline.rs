//! RFC 5545 / RFC 6350 içerik satırları: katlamayı açma, ad;parametre:değer
//! ayrıştırma, metin kaçışları ve 75 sekizliğe katlayarak yazma.
//!
//! iCalendar ve vCard aynı sözdizimini paylaşır. Outlook'un dışa aktardığı
//! vCard 2.1 dosyalarındaki `QUOTED-PRINTABLE` yumuşak satır sonları da burada
//! birleştirilir. Girdi boyutu ve satır sayısı sınırlıdır.

use rustlook_core::{DomainError, DomainResult};

/// Ayrıştırma sınırları.
#[derive(Debug, Clone, Copy)]
pub struct LineLimits {
    /// Toplam girdi (bayt).
    pub max_input_bytes: usize,
    /// Katlaması açılmış tek satır (bayt).
    pub max_line_bytes: usize,
    /// Satır sayısı.
    pub max_lines: usize,
}

impl Default for LineLimits {
    fn default() -> Self {
        Self { max_input_bytes: 16 * 1024 * 1024, max_line_bytes: 1024 * 1024, max_lines: 500_000 }
    }
}

/// Tek içerik satırı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentLine {
    /// Özellik adı (büyük harf, grup öneki atılmış: `item1.EMAIL` → `EMAIL`).
    pub name: String,
    /// Parametreler (ad büyük harf; değerler tırnaksız).
    pub params: Vec<(String, Vec<String>)>,
    /// Ham değer (kaçışlar çözülmemiş).
    pub value: String,
}

impl ContentLine {
    /// Parametrenin ilk değeri.
    #[must_use]
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .and_then(|(_, v)| v.first())
            .map(String::as_str)
    }

    /// Parametrenin tüm değerleri (virgüllü ve tekrar eden parametreler dahil).
    #[must_use]
    pub fn param_values(&self, name: &str) -> Vec<&str> {
        self.params
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(name))
            .flat_map(|(_, v)| v.iter().map(String::as_str))
            .collect()
    }

    /// `TYPE` değerlerinden biri verilen mi (vCard; büyük/küçük harf duyarsız).
    #[must_use]
    pub fn has_type(&self, wanted: &str) -> bool {
        self.param_values("TYPE").iter().flat_map(|v| v.split(',')).any(|v| v.trim().eq_ignore_ascii_case(wanted))
    }

    /// Kaçışları çözülmüş metin değeri.
    #[must_use]
    pub fn text(&self) -> String {
        unescape(&self.value)
    }
}

fn invalid(message: impl Into<String>) -> DomainError {
    DomainError::Validation(message.into())
}

/// Metni içerik satırlarına ayırır.
///
/// # Errors
/// Sınırlar aşılırsa veya satır sözdizimi bozuksa [`DomainError::Validation`].
/// Tanınmayan ama sözdizimi geçerli satırlar korunur; boş satırlar atlanır.
pub fn parse_lines(text: &str, limits: LineLimits) -> DomainResult<Vec<ContentLine>> {
    if text.len() > limits.max_input_bytes {
        return Err(invalid("takvim/kişi dosyası çok büyük"));
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut logical: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let continues = raw.starts_with(' ') || raw.starts_with('\t');
        match logical.last_mut() {
            Some(last) if continues => push_bounded(last, raw.get(1..).unwrap_or_default(), limits)?,
            // vCard 2.1: QUOTED-PRINTABLE yumuşak satır sonu ('=' ile biten satır).
            Some(last) if last.ends_with('=') && is_quoted_printable(last) => {
                last.pop();
                push_bounded(last, raw, limits)?;
            }
            _ => {
                if raw.is_empty() {
                    continue;
                }
                if logical.len() >= limits.max_lines {
                    return Err(invalid("çok fazla satır"));
                }
                let mut line = String::new();
                push_bounded(&mut line, raw, limits)?;
                logical.push(line);
            }
        }
    }
    logical.iter().filter(|l| !l.trim().is_empty()).map(|l| parse_line(l)).collect()
}

fn push_bounded(line: &mut String, more: &str, limits: LineLimits) -> DomainResult<()> {
    if line.len() + more.len() > limits.max_line_bytes {
        return Err(invalid("satır çok uzun"));
    }
    line.push_str(more);
    Ok(())
}

fn is_quoted_printable(line: &str) -> bool {
    let head = line.split(':').next().unwrap_or_default();
    head.to_ascii_uppercase().contains("QUOTED-PRINTABLE")
}

/// Tek mantıksal satırı ayrıştırır.
///
/// # Errors
/// `:` yoksa veya ad boşsa.
pub fn parse_line(line: &str) -> DomainResult<ContentLine> {
    let mut chars = line.char_indices().peekable();
    let mut name_end = line.len();
    while let Some(&(i, c)) = chars.peek() {
        if c == ';' || c == ':' {
            name_end = i;
            break;
        }
        chars.next();
    }
    let raw_name = line.get(..name_end).unwrap_or_default().trim();
    // Grup öneki (`item1.TEL`) atılır.
    let name = raw_name.rsplit('.').next().unwrap_or(raw_name).to_ascii_uppercase();
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(invalid(format!("geçersiz özellik adı: {raw_name}")));
    }
    let mut params = Vec::new();
    let mut rest = line.get(name_end..).unwrap_or_default();
    loop {
        if let Some(value) = rest.strip_prefix(':') {
            return Ok(ContentLine { name, params, value: value.to_owned() });
        }
        let Some(after) = rest.strip_prefix(';') else {
            return Err(invalid(format!("'{name}' satırında ':' yok")));
        };
        let (param, remaining) = parse_param(after)?;
        params.push(param);
        rest = remaining;
    }
}

fn parse_param(input: &str) -> DomainResult<((String, Vec<String>), &str)> {
    let name_end = input.find(['=', ';', ':']).ok_or_else(|| invalid("parametre sonlanmamış"))?;
    let name = input.get(..name_end).unwrap_or_default().trim().to_ascii_uppercase();
    let mut rest = input.get(name_end..).unwrap_or_default();
    let Some(after_eq) = rest.strip_prefix('=') else {
        // vCard 2.1: değersiz parametre (`TEL;WORK;VOICE:`) → TYPE=WORK.
        return Ok((("TYPE".to_owned(), vec![name]), rest));
    };
    rest = after_eq;
    let mut values = Vec::new();
    loop {
        let (value, remaining) = if let Some(quoted) = rest.strip_prefix('"') {
            let end = quoted.find('"').ok_or_else(|| invalid("kapanmamış tırnak"))?;
            (quoted.get(..end).unwrap_or_default().to_owned(), quoted.get(end + 1..).unwrap_or_default())
        } else {
            let end = rest.find([',', ';', ':']).unwrap_or(rest.len());
            (rest.get(..end).unwrap_or_default().to_owned(), rest.get(end..).unwrap_or_default())
        };
        values.push(caret_decode(&value));
        match remaining.strip_prefix(',') {
            Some(more) => rest = more,
            None => return Ok(((name, values), remaining)),
        }
    }
}

/// RFC 6868 parametre kaçışları (`^n`, `^^`, `^'`).
fn caret_decode(value: &str) -> String {
    if !value.contains('^') {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '^' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('\'') => out.push('"'),
            Some('^') => out.push('^'),
            Some(other) => {
                out.push('^');
                out.push(other);
            }
            None => out.push('^'),
        }
    }
    out
}

/// TEXT değer kaçışlarını çözer (`\n`, `\,`, `\;`, `\\`).
#[must_use]
pub fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// TEXT değeri için kaçış uygular.
#[must_use]
pub fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 8);
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            other => out.push(other),
        }
    }
    out
}

/// Bileşik değeri (`N`, `ADR`) `;` ile böler; kaçışlı `\;` bölmez.
#[must_use]
pub fn split_components(value: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for c in value.chars() {
        if escaped {
            current.push('\\');
            current.push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == ';' {
            parts.push(unescape(&std::mem::take(&mut current)));
        } else {
            current.push(c);
        }
    }
    parts.push(unescape(&current));
    parts
}

/// Virgüllü TEXT listesini (`CATEGORIES`) böler; kaçışlı `\,` bölmez.
#[must_use]
pub fn split_list(value: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for c in value.chars() {
        if escaped {
            current.push('\\');
            current.push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == ',' {
            parts.push(unescape(&std::mem::take(&mut current)));
        } else {
            current.push(c);
        }
    }
    parts.push(unescape(&current));
    parts
}

/// Parametre değeri; gerekirse tırnaklanır (tırnak işareti atılır).
#[must_use]
pub fn param_value(value: &str) -> String {
    let clean: String = value.chars().filter(|c| *c != '"' && !c.is_control()).collect();
    if clean.contains([';', ':', ',']) { format!("\"{clean}\"") } else { clean }
}

/// Satır yazıcı: CRLF ile biter, 75 sekizlikte UTF-8 sınırına saygılı katlar.
#[derive(Debug, Default)]
pub struct LineWriter {
    out: String,
}

impl LineWriter {
    /// Boş yazıcı.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `AD;PARAM=..:değer` satırını (değer kaçışlı verilmeli) katlayarak ekler.
    pub fn raw(&mut self, line: &str) {
        let mut width = 0;
        for c in line.chars() {
            let len = c.len_utf8();
            if width + len > 75 {
                self.out.push_str("\r\n ");
                width = 1;
            }
            self.out.push(c);
            width += len;
        }
        self.out.push_str("\r\n");
    }

    /// Kaçışlı metin değerli satır.
    pub fn text(&mut self, name: &str, value: &str) {
        self.raw(&format!("{name}:{}", escape(value)));
    }

    /// Değer doluysa metin satırı.
    pub fn opt_text(&mut self, name: &str, value: Option<&str>) {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            self.text(name, value);
        }
    }

    /// Sonuç.
    #[must_use]
    pub fn finish(self) -> String {
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfolds_and_parses_params() {
        let text = "BEGIN:VEVENT\r\nSUMMARY:Uzun bir\r\n  başlık\r\nATTENDEE;CN=\"Yılmaz, Deniz\";ROLE=REQ-PARTICIPANT;\r\n PARTSTAT=ACCEPTED:mailto:deniz@ornek.com\r\nEND:VEVENT\r\n";
        let lines = parse_lines(text, LineLimits::default()).unwrap();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[1].text(), "Uzun bir başlık");
        assert_eq!(lines[2].param("cn"), Some("Yılmaz, Deniz"));
        assert_eq!(lines[2].param("PARTSTAT"), Some("ACCEPTED"));
        assert_eq!(lines[2].value, "mailto:deniz@ornek.com");
    }

    #[test]
    fn vcard21_bare_params_groups_and_quoted_printable() {
        let text = "item1.TEL;WORK;VOICE:+90 212\nNOTE;ENCODING=QUOTED-PRINTABLE:sat=C4=B1r=\n=20devam\n";
        let lines = parse_lines(text, LineLimits::default()).unwrap();
        assert_eq!(lines[0].name, "TEL");
        assert!(lines[0].has_type("work") && lines[0].has_type("VOICE"));
        assert_eq!(lines[1].value, "sat=C4=B1r=20devam");
    }

    #[test]
    fn escaping_round_trips_and_components_split() {
        let original = "a;b,c\\d\nyeni";
        assert_eq!(unescape(&escape(original)), original);
        assert_eq!(split_components("Yılmaz;Deniz\\;Can;;Dr."), vec!["Yılmaz", "Deniz;Can", "", "Dr."]);
        assert_eq!(caret_decode("a^nb^'c^^"), "a\nb\"c^");
    }

    #[test]
    fn folding_respects_utf8_and_width() {
        let mut w = LineWriter::new();
        w.text("DESCRIPTION", &"ğüşiöç".repeat(30));
        let out = w.finish();
        for line in out.split("\r\n") {
            assert!(line.len() <= 75, "{} bayt", line.len());
        }
        let parsed = parse_lines(&out, LineLimits::default()).unwrap();
        assert_eq!(parsed[0].text(), "ğüşiöç".repeat(30));
    }

    #[test]
    fn limits_and_garbage_are_rejected() {
        assert!(parse_lines("NOCOLON\n", LineLimits::default()).is_err());
        assert!(parse_lines("X;A=\"open:v\n", LineLimits::default()).is_err());
        let small = LineLimits { max_input_bytes: 10, ..LineLimits::default() };
        assert!(parse_lines("SUMMARY:çok uzun girdi", small).is_err());
    }
}
