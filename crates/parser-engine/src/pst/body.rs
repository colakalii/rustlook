//! Sıkıştırılmış RTF gövdeden (`PidTagRtfCompressed`) HTML veya düz metin.
//!
//! Outlook HTML iletileri çoğu zaman yalnız RTF olarak saklar ve HTML'i RTF
//! içine gömer (`\fromhtml1`, [MS-OXRTFEX]). Bu modül gömülü HTML'i geri
//! çıkarır; HTML yoksa RTF denetim sözcüklerini atıp düz metin üretir.

use crate::tnef::rtf;
use rustlook_core::DomainResult;

/// Açılmış RTF'den çıkarılan gövde.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtfBody {
    /// Gömülü HTML.
    Html(String),
    /// Düz metin.
    Text(String),
}

/// Sıkıştırılmış RTF'yi açar ve gövdeyi çıkarır.
///
/// # Errors
/// Sıkıştırma bozuksa veya çıktı sınırı aşılırsa.
pub fn from_compressed_rtf(data: &[u8], max_output: usize, codepage: u16) -> DomainResult<RtfBody> {
    let raw = rtf::decompress(data, max_output)?;
    Ok(from_rtf(&raw, codepage))
}

/// Açık RTF'den gövde çıkarır.
#[must_use]
pub fn from_rtf(raw: &[u8], default_codepage: u16) -> RtfBody {
    let html = raw.windows(10).any(|w| w == b"\\fromhtml1");
    let codepage = ansicpg(raw).unwrap_or(default_codepage);
    let text = Deencapsulator::new(raw, codepage, html).run();
    if html { RtfBody::Html(text) } else { RtfBody::Text(text) }
}

fn ansicpg(raw: &[u8]) -> Option<u16> {
    let at = raw.windows(8).position(|w| w == b"\\ansicpg")?;
    let digits: String = raw.get(at + 8..)?.iter().take_while(|b| b.is_ascii_digit()).map(|b| char::from(*b)).collect();
    digits.parse().ok()
}

struct Deencapsulator<'a> {
    raw: &'a [u8],
    pos: usize,
    html: bool,
    codepage: u16,
    out: String,
    pending: Vec<u8>,
}

/// Grup durumu.
#[derive(Clone, Copy)]
struct State {
    /// `\*\htmltag` içinde (HTML olarak yazılır).
    htmltag: bool,
    /// `\htmlrtf` etkin (yalnız RTF görüntüsü; atlanır).
    htmlrtf: bool,
    /// Yok sayılan hedef (`\*\…`, `\fonttbl`, `\colortbl`, …).
    skip: bool,
    /// `\ucN`: `\u` sonrasında atlanacak yedek karakter sayısı.
    uc: usize,
}

impl<'a> Deencapsulator<'a> {
    fn new(raw: &'a [u8], codepage: u16, html: bool) -> Self {
        Self { raw, pos: 0, html, codepage, out: String::new(), pending: Vec::new() }
    }

    fn encoding(&self) -> &'static encoding_rs::Encoding {
        match self.codepage {
            1250 => encoding_rs::WINDOWS_1250,
            1251 => encoding_rs::WINDOWS_1251,
            1253 => encoding_rs::WINDOWS_1253,
            1254 => encoding_rs::WINDOWS_1254,
            1255 => encoding_rs::WINDOWS_1255,
            1256 => encoding_rs::WINDOWS_1256,
            1257 => encoding_rs::WINDOWS_1257,
            65001 => encoding_rs::UTF_8,
            _ => encoding_rs::WINDOWS_1252,
        }
    }

    fn flush(&mut self) {
        if !self.pending.is_empty() {
            let decoded = self.encoding().decode(&self.pending).0.into_owned();
            self.out.push_str(&decoded);
            self.pending.clear();
        }
    }

    fn emit_byte(&mut self, state: State, byte: u8) {
        if self.visible(state) {
            self.pending.push(byte);
        }
    }

    fn emit_str(&mut self, state: State, text: &str) {
        if self.visible(state) {
            self.flush();
            self.out.push_str(text);
        }
    }

    fn visible(&self, state: State) -> bool {
        if state.skip && !state.htmltag {
            return false;
        }
        if self.html { state.htmltag || !state.htmlrtf } else { true }
    }

    fn run(mut self) -> String {
        let mut stack: Vec<State> = Vec::new();
        let mut state = State { htmltag: false, htmlrtf: false, skip: false, uc: 1 };
        let mut skip_chars = 0_usize;
        let mut group_start = false;
        while let Some(&byte) = self.raw.get(self.pos) {
            match byte {
                b'{' => {
                    stack.push(state);
                    self.pos += 1;
                    group_start = true;
                    continue;
                }
                b'}' => {
                    state = stack.pop().unwrap_or(state);
                    self.pos += 1;
                }
                b'\\' => {
                    let (word, param) = self.control();
                    let at_start = group_start;
                    match word.as_str() {
                        "*" if at_start => state.skip = true,
                        "htmltag" => {
                            state.htmltag = true;
                            state.skip = false;
                        }
                        "htmlrtf" => state.htmlrtf = param != Some(0),
                        "fonttbl" | "colortbl" | "stylesheet" | "info" | "pict" | "header" | "footer" | "listtable" | "listoverridetable" | "generator" => {
                            state.skip = true;
                        }
                        "par" | "line" => self.emit_str(state, if self.html { "\r\n" } else { "\n" }),
                        "tab" => self.emit_str(state, "\t"),
                        "uc" => state.uc = usize::try_from(param.unwrap_or(1)).unwrap_or(1),
                        "u" => {
                            let code = param.unwrap_or(0);
                            let code = if code < 0 { code + 65_536 } else { code };
                            if let Some(c) = u32::try_from(code).ok().and_then(char::from_u32) {
                                let mut buffer = [0_u8; 4];
                                self.emit_str(state, c.encode_utf8(&mut buffer));
                            }
                            skip_chars = state.uc;
                        }
                        "'" => {
                            if skip_chars > 0 {
                                skip_chars -= 1;
                            } else if let Some(value) = param.and_then(|p| u8::try_from(p).ok()) {
                                self.emit_byte(state, value);
                            }
                        }
                        "\\" | "{" | "}" => {
                            if skip_chars > 0 {
                                skip_chars -= 1;
                            } else if let Some(&c) = word.as_bytes().first() {
                                self.emit_byte(state, c);
                            }
                        }
                        "~" => self.emit_str(state, "\u{a0}"),
                        "_" => self.emit_str(state, "-"),
                        _ => {}
                    }
                }
                b'\r' | b'\n' => self.pos += 1,
                _ => {
                    if skip_chars > 0 {
                        skip_chars -= 1;
                    } else {
                        self.emit_byte(state, byte);
                    }
                    self.pos += 1;
                }
            }
            group_start = false;
        }
        self.flush();
        if self.html { self.out } else { self.out.trim().to_owned() }
    }

    /// `\word[-]N[ ]`, `\'hh` veya `\` + simge okur.
    fn control(&mut self) -> (String, Option<i64>) {
        self.pos += 1; // '\'
        let Some(&first) = self.raw.get(self.pos) else { return (String::new(), None) };
        if first == b'\'' {
            let hex = self.raw.get(self.pos + 1..self.pos + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| i64::from_str_radix(h, 16).ok());
            self.pos += 3;
            return ("'".into(), hex);
        }
        if !first.is_ascii_alphabetic() {
            self.pos += 1;
            return (char::from(first).to_string(), None);
        }
        let start = self.pos;
        while self.raw.get(self.pos).is_some_and(u8::is_ascii_alphabetic) {
            self.pos += 1;
        }
        let word = String::from_utf8_lossy(self.raw.get(start..self.pos).unwrap_or_default()).into_owned();
        let number_start = self.pos;
        if self.raw.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self.raw.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        let param = std::str::from_utf8(self.raw.get(number_start..self.pos).unwrap_or_default()).ok().and_then(|n| n.parse().ok());
        if self.raw.get(self.pos) == Some(&b' ') {
            self.pos += 1;
        }
        (word, param)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_encapsulated_html() {
        let rtf = br"{\rtf1\ansi\ansicpg1254\fromhtml1 \deff0{\fonttbl{\f0\fswiss Arial;}}{\*\htmltag19 <html>}{\*\htmltag34 <body>}\htmlrtf {\htmlrtf0 S\'f6zle\'feme {\*\htmltag84 <b>}haz\'fdr{\*\htmltag92 </b>}\htmlrtf }\htmlrtf0 \par {\*\htmltag58 </body>}{\*\htmltag27 </html>}}";
        assert_eq!(from_rtf(rtf, 1252), RtfBody::Html("<html><body>Sözleşme <b>hazır</b>\r\n</body></html>".into()));
    }

    #[test]
    fn plain_rtf_to_text() {
        let rtf = br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0 Calibri;}}\f0 Merhaba\par D\u252?nya \{ok\}}";
        assert_eq!(from_rtf(rtf, 1252), RtfBody::Text("Merhaba\nDünya {ok}".into()));
    }
}
