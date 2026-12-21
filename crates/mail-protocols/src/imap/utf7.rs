//! IMAP posta kutusu adları için "değiştirilmiş UTF-7" (RFC 3501 §5.1.3).
//!
//! Sunucu `Gönderilmiş Öğeler` adını `G&APY-nderilmi&AV8- &ANY-&AR8-eler`
//! biçiminde gönderir; komutlarda bu kodlu ad, arayüzde çözülmüş ad kullanılır.

use base64::Engine as _;
use base64::alphabet::IMAP_MUTF7;
use base64::engine::{GeneralPurpose, GeneralPurposeConfig, DecodePaddingMode};
use rustlook_core::{DomainError, DomainResult};

const ENGINE: GeneralPurpose = GeneralPurpose::new(
    &IMAP_MUTF7,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(DecodePaddingMode::RequireNone),
);

/// Kodlu adı çözer.
///
/// # Errors
/// Kodlama geçersizse [`DomainError::Integrity`].
pub fn decode(encoded: &str) -> DomainResult<String> {
    let mut out = String::with_capacity(encoded.len());
    let mut rest = encoded;
    while let Some(start) = rest.find('&') {
        out.push_str(rest.get(..start).unwrap_or_default());
        let after = rest.get(start + 1..).unwrap_or_default();
        let end = after
            .find('-')
            .ok_or_else(|| DomainError::Integrity(format!("kapanmamış UTF-7 dizisi: {encoded:?}")))?;
        let chunk = after.get(..end).unwrap_or_default();
        if chunk.is_empty() {
            out.push('&');
        } else {
            let bytes = ENGINE
                .decode(chunk)
                .map_err(|e| DomainError::Integrity(format!("UTF-7 base64: {e}")))?;
            if bytes.len() % 2 != 0 {
                return Err(DomainError::Integrity("UTF-7 dizisi tek sayıda bayt".into()));
            }
            let units = bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_be_bytes(*pair));
            for ch in char::decode_utf16(units) {
                out.push(ch.map_err(|_| DomainError::Integrity("UTF-7 içinde geçersiz UTF-16".into()))?);
            }
        }
        rest = after.get(end + 1..).unwrap_or_default();
    }
    out.push_str(rest);
    Ok(out)
}

/// Adı kodlar (klasör oluşturma/yeniden adlandırma için).
#[must_use]
pub fn encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut pending: Vec<u16> = Vec::new();
    let flush = |pending: &mut Vec<u16>, out: &mut String| {
        if !pending.is_empty() {
            let bytes: Vec<u8> = pending.iter().flat_map(|u| u.to_be_bytes()).collect();
            out.push('&');
            out.push_str(&ENGINE.encode(bytes));
            out.push('-');
            pending.clear();
        }
    };
    for ch in name.chars() {
        if (' '..='~').contains(&ch) {
            flush(&mut pending, &mut out);
            if ch == '&' {
                out.push_str("&-");
            } else {
                out.push(ch);
            }
        } else {
            let mut buf = [0_u16; 2];
            pending.extend_from_slice(ch.encode_utf16(&mut buf));
        }
    }
    flush(&mut pending, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_turkish_and_ampersand() -> DomainResult<()> {
        for name in ["Gönderilmiş Öğeler", "Taslaklar", "R&D", "日本語", "a😀b", "Çöp/İş"] {
            let encoded = encode(name);
            assert!(encoded.is_ascii(), "{encoded}");
            assert_eq!(decode(&encoded)?, name);
        }
        Ok(())
    }

    #[test]
    fn decodes_rfc_example_and_rejects_garbage() -> DomainResult<()> {
        assert_eq!(decode("~peter/mail/&U,BTFw-/&ZeVnLIqe-")?, "~peter/mail/台北/日本語");
        assert_eq!(decode("R&-D")?, "R&D");
        assert!(decode("&AAA").is_err());
        assert!(decode("&AGE").is_err());
        Ok(())
    }
}
