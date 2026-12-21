//! Akış tabanlı aktarım kodlaması çözücüleri (RFC 2045).
//!
//! Girdi istenen her noktada bölünebilir (dört karakterlik base64 grubunun veya
//! `=XX` dizisinin ortası dahil); durum çağrılar arasında korunur. Bozuk girdiye
//! karşı hoşgörülüdür: geçersiz karakterler atlanır, yarım diziler olduğu gibi yazılır.

/// `Content-Transfer-Encoding`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransferEncoding {
    /// `7bit`, `8bit`, `binary` veya tanınmayan değer: dokunulmaz.
    #[default]
    Identity,
    /// `base64`.
    Base64,
    /// `quoted-printable`.
    QuotedPrintable,
}

impl TransferEncoding {
    /// Başlık değerinden (büyük/küçük harf duyarsız, yorumlar atılır).
    #[must_use]
    pub fn from_header(value: &str) -> Self {
        let value = value.split('(').next().unwrap_or_default().trim();
        if value.eq_ignore_ascii_case("base64") {
            Self::Base64
        } else if value.eq_ignore_ascii_case("quoted-printable") {
            Self::QuotedPrintable
        } else {
            Self::Identity
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QpState {
    Normal,
    Equals,
    Hex(u8),
    SoftCr,
}

/// Durumlu çözücü.
#[derive(Debug, Clone)]
pub(crate) enum TransferDecoder {
    Identity,
    Base64 { acc: u32, bits: u8 },
    QuotedPrintable(QpState),
}

fn base64_value(byte: u8) -> Option<u32> {
    let value = match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' | b'-' => 62,
        b'/' | b'_' => 63,
        _ => return None,
    };
    Some(u32::from(value))
}

fn hex_value(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).and_then(|v| u8::try_from(v).ok())
}

impl TransferDecoder {
    pub(crate) fn new(encoding: TransferEncoding) -> Self {
        match encoding {
            TransferEncoding::Identity => Self::Identity,
            TransferEncoding::Base64 => Self::Base64 { acc: 0, bits: 0 },
            TransferEncoding::QuotedPrintable => Self::QuotedPrintable(QpState::Normal),
        }
    }

    /// Çözülen baytları `out`'a ekler.
    pub(crate) fn decode(&mut self, input: &[u8], out: &mut Vec<u8>) {
        match self {
            Self::Identity => out.extend_from_slice(input),
            Self::Base64 { acc, bits } => {
                out.reserve(input.len() / 4 * 3 + 3);
                for &byte in input {
                    let Some(value) = base64_value(byte) else {
                        continue;
                    };
                    *acc = ((*acc << 6) | value) & 0x00FF_FFFF;
                    *bits += 6;
                    if *bits >= 8 {
                        *bits -= 8;
                        out.push(((*acc >> *bits) & 0xFF) as u8);
                    }
                }
            }
            Self::QuotedPrintable(state) => {
                out.reserve(input.len());
                for &byte in input {
                    *state = qp_step(*state, byte, out);
                }
            }
        }
    }

    /// Akış sonu: yarım dizileri boşaltır.
    pub(crate) fn finish(&mut self, out: &mut Vec<u8>) {
        if let Self::QuotedPrintable(state) = self {
            match *state {
                QpState::Equals => out.push(b'='),
                QpState::Hex(h) => out.extend_from_slice(&[b'=', h]),
                QpState::Normal | QpState::SoftCr => {}
            }
            *state = QpState::Normal;
        }
    }
}

fn qp_step(state: QpState, byte: u8, out: &mut Vec<u8>) -> QpState {
    match state {
        QpState::Normal => {
            if byte == b'=' {
                QpState::Equals
            } else {
                out.push(byte);
                QpState::Normal
            }
        }
        QpState::Equals => match byte {
            b'\r' => QpState::SoftCr,
            b'\n' => QpState::Normal,
            // Satır sonundan önceki boşluklar (=  \r\n) yumuşak kırılmanın parçası sayılır.
            b' ' | b'\t' => QpState::Equals,
            _ if hex_value(byte).is_some() => QpState::Hex(byte),
            _ => {
                out.extend_from_slice(&[b'=', byte]);
                QpState::Normal
            }
        },
        QpState::Hex(high) => match (hex_value(high), hex_value(byte)) {
            (Some(h), Some(l)) => {
                out.push((h << 4) | l);
                QpState::Normal
            }
            _ => {
                out.extend_from_slice(&[b'=', high]);
                qp_step(QpState::Normal, byte, out)
            }
        },
        QpState::SoftCr => {
            if byte == b'\n' {
                QpState::Normal
            } else {
                qp_step(QpState::Normal, byte, out)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_split(encoding: TransferEncoding, input: &[u8], split: usize) -> Vec<u8> {
        let mut decoder = TransferDecoder::new(encoding);
        let mut out = Vec::new();
        let (a, b) = input.split_at(split.min(input.len()));
        decoder.decode(a, &mut out);
        decoder.decode(b, &mut out);
        decoder.finish(&mut out);
        out
    }

    #[test]
    fn base64_any_split() {
        let input = b"TWVyaGFi\r\nYSBkw7xu\r\neWEh";
        for split in 0..=input.len() {
            assert_eq!(decode_split(TransferEncoding::Base64, input, split), "Merhaba dünya!".as_bytes());
        }
    }

    #[test]
    fn quoted_printable_any_split() {
        let input = b"G=C3=BCnayd=C4=B1n, uzun bir sat=\r\n\xC4\xB1r =3D test=\nbitti=";
        let expected = "Günaydın, uzun bir satır = testbitti=".as_bytes();
        for split in 0..=input.len() {
            assert_eq!(decode_split(TransferEncoding::QuotedPrintable, input, split), expected, "split {split}");
        }
    }

    #[test]
    fn quoted_printable_is_lenient() {
        assert_eq!(decode_split(TransferEncoding::QuotedPrintable, b"a=ZZb=4", 3), b"a=ZZb=4");
    }

    #[test]
    fn header_parsing() {
        assert_eq!(TransferEncoding::from_header(" BASE64 "), TransferEncoding::Base64);
        assert_eq!(TransferEncoding::from_header("quoted-printable (yorum)"), TransferEncoding::QuotedPrintable);
        assert_eq!(TransferEncoding::from_header("8bit"), TransferEncoding::Identity);
    }
}
