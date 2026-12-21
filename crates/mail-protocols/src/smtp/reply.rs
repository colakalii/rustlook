//! SMTP yanıtları (RFC 5321 §4.2) ve gelişmiş durum kodları (RFC 3463).

use rustlook_core::{DomainError, DomainResult};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

/// Tek yanıt satırının üst sınırı (RFC 5321: 512; geniş tutuldu).
const MAX_LINE: usize = 4096;
/// Çok satırlı yanıtın en fazla satırı.
const MAX_LINES: usize = 128;

/// Sunucu yanıtı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// Üç haneli kod.
    pub code: u16,
    /// Metin satırları (kod ve ayraç olmadan).
    pub lines: Vec<String>,
}

impl Reply {
    /// 2xx.
    #[must_use]
    pub const fn is_success(&self) -> bool {
        self.code >= 200 && self.code < 300
    }

    /// 3xx (ara yanıt: 334, 354).
    #[must_use]
    pub const fn is_intermediate(&self) -> bool {
        self.code >= 300 && self.code < 400
    }

    /// 4xx: geçici.
    #[must_use]
    pub const fn is_transient(&self) -> bool {
        self.code >= 400 && self.code < 500
    }

    /// Tek satırlık özet.
    #[must_use]
    pub fn text(&self) -> String {
        format!("{} {}", self.code, self.lines.join(" / "))
    }

    /// Beklenmeyen yanıtı domain hatasına çevirir: 4xx geçici (ağ), 5xx kalıcı (doğrulama).
    #[must_use]
    pub fn into_error(self, context: &str) -> DomainError {
        if self.is_transient() {
            DomainError::Network(format!("SMTP {context}: {}", self.text()))
        } else {
            DomainError::Validation(format!("SMTP {context} reddedildi: {}", self.text()))
        }
    }
}

/// Bir yanıtı (çok satırlı olabilir) okur.
///
/// # Errors
/// Bağlantı kapanırsa veya biçim bozuksa [`DomainError::Network`].
pub async fn read_reply<R: AsyncBufRead + Unpin>(reader: &mut R) -> DomainResult<Reply> {
    let mut lines = Vec::new();
    let mut code = None;
    loop {
        let mut raw = Vec::with_capacity(128);
        let n = (&mut *reader)
            .take(u64::try_from(MAX_LINE).unwrap_or(u64::MAX))
            .read_until(b'\n', &mut raw)
            .await
            .map_err(|e| DomainError::Network(format!("SMTP yanıtı okunamadı: {e}")))?;
        if n == 0 {
            return Err(DomainError::Network("SMTP sunucusu bağlantıyı kapattı".into()));
        }
        if !raw.ends_with(b"\n") {
            return Err(DomainError::Network("SMTP yanıt satırı çok uzun".into()));
        }
        let line = String::from_utf8_lossy(&raw);
        let line = line.trim_end_matches(['\r', '\n']);
        let (digits, rest) = (line.get(..3), line.get(3..).unwrap_or_default());
        let this_code = digits
            .and_then(|d| d.parse::<u16>().ok())
            .filter(|c| (200..600).contains(c))
            .ok_or_else(|| DomainError::Network(format!("SMTP yanıtı anlaşılamadı: {line:?}")))?;
        if code.is_some_and(|c| c != this_code) {
            return Err(DomainError::Network("SMTP çok satırlı yanıtta kod değişti".into()));
        }
        code = Some(this_code);
        let more = rest.starts_with('-');
        lines.push(rest.get(1..).unwrap_or_default().to_owned());
        if lines.len() > MAX_LINES {
            return Err(DomainError::Network("SMTP yanıtı çok uzun".into()));
        }
        if !more {
            return Ok(Reply {
                code: this_code,
                lines,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn parses_multiline_and_classifies() -> DomainResult<()> {
        let data: &[u8] = b"250-mx.example.com\r\n250-SIZE 1000\r\n250 DSN\r\n451 4.7.1 Try later\r\n";
        let mut reader = BufReader::new(data);
        let ehlo = read_reply(&mut reader).await?;
        assert_eq!(ehlo.code, 250);
        assert_eq!(ehlo.lines, vec!["mx.example.com", "SIZE 1000", "DSN"]);
        let later = read_reply(&mut reader).await?;
        assert!(later.is_transient());
        assert!(matches!(later.into_error("RCPT"), DomainError::Network(_)));
        assert!(read_reply(&mut reader).await.is_err(), "EOF");
        Ok(())
    }

    #[tokio::test]
    async fn rejects_garbage_and_mixed_codes() {
        let mut garbage = BufReader::new(&b"hello\r\n"[..]);
        assert!(read_reply(&mut garbage).await.is_err());
        let mut mixed = BufReader::new(&b"250-a\r\n251 b\r\n"[..]);
        assert!(read_reply(&mut mixed).await.is_err());
    }
}
