//! Karakter seti normalizasyonu: her metin parçası UTF-8'e akışla çevrilir.
//!
//! Öncelik sırası: `encoding_rs` (WHATWG etiketleri; akış tabanlı, sınırda bölünen
//! çok baytlı karakterleri doğru birleştirir) → `mail-parser`'ın ek çözücüleri
//! (UTF-7 vb., arabellekli) → windows-1252 (uyarıyla).

use crate::ParseWarning;
use encoding_rs::{CoderResult, Decoder, Encoding};

/// Arabellekli (akış desteklemeyen) çözücülerin bir kerede işlediği en büyük blok.
const BUFFERED_FLUSH: usize = 256 * 1024;

/// Bir metin parçasının UTF-8'e çözücüsü.
pub(crate) enum TextDecoder {
    Streaming(Decoder),
    /// UTF-8 (etiketsiz, `utf-8` veya `us-ascii`): geçerli diziler UTF-8 olarak,
    /// geçersiz baytlar U+FFFD yerine windows-1254 olarak çözülür. Outlook ve
    /// bazı istemciler UTF-8 bildirip gövdeye ham `0xA0` (bölünmez boşluk) veya
    /// kod sayfası baytları koyar; katı çözüm bunları "�" yapar.
    Lenient { pending: Vec<u8> },
    Buffered { charset: mail_parser::Charset, pending: Vec<u8> },
}

impl std::fmt::Debug for TextDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Streaming(decoder) => write!(f, "Streaming({})", decoder.encoding().name()),
            Self::Lenient { .. } => f.write_str("Lenient(UTF-8)"),
            Self::Buffered { charset, .. } => write!(f, "Buffered({charset:?})"),
        }
    }
}

/// Etiketi temizler ve yaygın, standart dışı takma adları düzeltir.
fn clean_label(label: &str) -> String {
    let label = label.trim().trim_matches(|c| c == '"' || c == '\'').trim().to_ascii_lowercase();
    match label.as_str() {
        "utf8" | "unicode-1-1-utf-8" => "utf-8".to_owned(),
        "cp1252" | "ansi" => "windows-1252".to_owned(),
        "cp1254" => "windows-1254".to_owned(),
        "latin5" => "iso-8859-9".to_owned(),
        _ => label,
    }
}

impl TextDecoder {
    /// Parçanın `charset` parametresine göre. Parametre yoksa UTF-8 varsayılır
    /// (geçersiz baytlar U+FFFD olur).
    pub(crate) fn for_label(label: Option<&str>, warnings: &mut Vec<ParseWarning>) -> Self {
        let Some(raw) = label.filter(|l| !l.trim().is_empty()) else {
            return Self::Lenient { pending: Vec::new() };
        };
        let label = clean_label(raw);
        if matches!(label.as_str(), "utf-8" | "us-ascii" | "ascii" | "us_ascii" | "ansi_x3.4-1968") {
            return Self::Lenient { pending: Vec::new() };
        }
        if let Some(encoding) = Encoding::for_label(label.as_bytes()) {
            // WHATWG "replacement" kodlaması (ör. iso-2022-kr) her şeyi U+FFFD yapar;
            // mail-parser'ın gerçek çözücüsünü tercih et.
            if encoding != encoding_rs::REPLACEMENT {
                return Self::Streaming(encoding.new_decoder());
            }
        }
        if let Some(charset) = mail_parser::Charset::from_label(label.as_bytes()) {
            return Self::Buffered {
                charset,
                pending: Vec::new(),
            };
        }
        warnings.push(ParseWarning::UnknownCharset { label });
        Self::Streaming(encoding_rs::WINDOWS_1252.new_decoder())
    }

    /// Çözülen metni `out`'a ekler.
    pub(crate) fn decode(&mut self, input: &[u8], out: &mut String) {
        match self {
            Self::Streaming(decoder) => stream(decoder, input, out, false),
            Self::Lenient { pending } => lenient(pending, input, out, false),
            Self::Buffered { charset, pending } => {
                pending.extend_from_slice(input);
                if pending.len() >= BUFFERED_FLUSH {
                    charset.decode_append(pending, out);
                    pending.clear();
                }
            }
        }
    }

    /// Akış sonu.
    pub(crate) fn finish(&mut self, out: &mut String) {
        match self {
            Self::Streaming(decoder) => stream(decoder, &[], out, true),
            Self::Lenient { pending } => lenient(pending, &[], out, true),
            Self::Buffered { charset, pending } => {
                charset.decode_append(pending, out);
                pending.clear();
            }
        }
    }
}

/// Geçersiz UTF-8 dizileri için yedek kodlama (Türkçe Windows).
const LENIENT_FALLBACK: &Encoding = encoding_rs::WINDOWS_1254;

/// Hoşgörülü UTF-8 akış çözümü. Parça sınırında yarım kalan çok baytlı dizi
/// `pending`'de bekler; geçersiz baytlar [`LENIENT_FALLBACK`] ile çözülür.
fn lenient(pending: &mut Vec<u8>, input: &[u8], out: &mut String, last: bool) {
    pending.extend_from_slice(input);
    let mut rest: &[u8] = pending.as_slice();
    let mut keep: &[u8] = &[];
    out.reserve(rest.len());
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                rest = &[];
            }
            Err(error) => {
                let (valid, tail) = rest.split_at(error.valid_up_to());
                out.push_str(std::str::from_utf8(valid).unwrap_or_default());
                match error.error_len() {
                    Some(len) => {
                        let (bad, after) = tail.split_at(len.min(tail.len()));
                        out.push_str(&LENIENT_FALLBACK.decode_without_bom_handling(bad).0);
                        rest = after;
                    }
                    None if last => {
                        out.push_str(&LENIENT_FALLBACK.decode_without_bom_handling(tail).0);
                        rest = &[];
                    }
                    None => {
                        keep = tail;
                        rest = &[];
                    }
                }
            }
        }
    }
    let keep = keep.to_vec();
    *pending = keep;
}

fn stream(decoder: &mut Decoder, mut input: &[u8], out: &mut String, last: bool) {
    loop {
        let needed = decoder.max_utf8_buffer_length(input.len()).unwrap_or(input.len().saturating_mul(3) + 16);
        out.reserve(needed);
        let (result, read, _) = decoder.decode_to_string(input, out, last);
        input = input.get(read..).unwrap_or_default();
        match result {
            CoderResult::InputEmpty => break,
            CoderResult::OutputFull => continue,
        }
    }
}

/// Windows kod sayfası numarası (TNEF, `PR_INTERNET_CPID`) → kodlama.
#[must_use]
pub fn encoding_for_codepage(codepage: u32) -> Option<&'static Encoding> {
    use encoding_rs as e;
    Some(match codepage {
        65001 => e::UTF_8,
        1200 => e::UTF_16LE,
        1201 => e::UTF_16BE,
        874 => e::WINDOWS_874,
        932 => e::SHIFT_JIS,
        936 => e::GBK,
        949 => e::EUC_KR,
        950 => e::BIG5,
        1250 => e::WINDOWS_1250,
        1251 => e::WINDOWS_1251,
        1252 | 28591 | 20127 | 437 | 850 => e::WINDOWS_1252,
        1253 => e::WINDOWS_1253,
        1254 | 28599 => e::WINDOWS_1254,
        1255 => e::WINDOWS_1255,
        1256 => e::WINDOWS_1256,
        1257 => e::WINDOWS_1257,
        1258 => e::WINDOWS_1258,
        20866 => e::KOI8_R,
        21866 => e::KOI8_U,
        28592 => e::ISO_8859_2,
        28595 => e::ISO_8859_5,
        28597 => e::ISO_8859_7,
        28605 => e::ISO_8859_15,
        50220..=50222 => e::ISO_2022_JP,
        51932 => e::EUC_JP,
        54936 => e::GB18030,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_all(label: Option<&str>, chunks: &[&[u8]]) -> (String, Vec<ParseWarning>) {
        let mut warnings = Vec::new();
        let mut decoder = TextDecoder::for_label(label, &mut warnings);
        let mut out = String::new();
        for chunk in chunks {
            decoder.decode(chunk, &mut out);
        }
        decoder.finish(&mut out);
        (out, warnings)
    }

    #[test]
    fn utf8_split_inside_character() {
        let bytes = "ğüşİöç".as_bytes();
        let (a, b) = bytes.split_at(3);
        assert_eq!(decode_all(Some("UTF-8"), &[a, b]).0, "ğüşİöç");
    }

    #[test]
    fn turkish_legacy_charsets() {
        // "Şükran" iso-8859-9 / windows-1254.
        let bytes: &[u8] = &[0xDE, 0xFC, 0x6B, 0x72, 0x61, 0x6E];
        assert_eq!(decode_all(Some("iso-8859-9"), &[bytes]).0, "Şükran");
        assert_eq!(decode_all(Some("\"Windows-1254\""), &[bytes]).0, "Şükran");
    }

    #[test]
    fn utf7_uses_buffered_fallback() {
        let (text, warnings) = decode_all(Some("utf-7"), &[b"Hi Mom -+Jjo--!"]);
        assert_eq!(text, "Hi Mom -\u{263A}-!");
        assert!(warnings.is_empty());
    }

    #[test]
    fn unknown_label_warns_and_falls_back() {
        let (text, warnings) = decode_all(Some("x-bilinmeyen"), &[b"abc\xE9"]);
        assert_eq!(text, "abcé");
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn utf8_with_stray_codepage_bytes() {
        // UTF-8 bildirilmiş, içinde ham 0xA0 (nbsp) ve windows-1254 "ı" (0xFD) var.
        let bytes: &[u8] = b"Say\xC4\xB1n\xA0Samet \xFDyi \xC3\x87a\xC4\x9F";
        let text = decode_all(Some("utf-8"), &[bytes]).0;
        assert_eq!(text, "Sayın\u{a0}Samet ıyi Çağ");
        assert!(!text.contains('\u{fffd}'));
        // Etiketsiz ve parça sınırında bölünmüş.
        let (a, b) = bytes.split_at(4);
        assert_eq!(decode_all(None, &[a, b]).0, "Sayın\u{a0}Samet ıyi Çağ");
        // Sonda yarım dizi.
        assert_eq!(decode_all(Some("us-ascii"), &[b"ok\xC4"]).0, "okÄ");
    }

    #[test]
    fn codepages() {
        assert_eq!(encoding_for_codepage(1254), Some(encoding_rs::WINDOWS_1254));
        assert_eq!(encoding_for_codepage(9999), None);
    }
}
