//! POP3 tel biçimi (RFC 1939, RFC 2449): durum satırları, kısa çok satırlı
//! yanıtlar ve iletilerin akış halinde nokta-çözülmesi (dot-unstuffing).

use rustlook_core::{DomainError, DomainResult};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Tek satırın üst sınırı (RFC 2449: 512; geniş tutuldu).
pub(crate) const MAX_LINE: usize = 4096;
/// Kısa çok satırlı yanıtlarda (CAPA, UIDL, LIST) en fazla satır.
const MAX_LIST_LINES: usize = 5_000_000;
/// İleti aktarımında tampon.
const OUT_CHUNK: usize = 64 * 1024;

/// `+OK` / `-ERR` durum satırı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Status {
    /// `+OK metin`.
    Ok(String),
    /// `-ERR metin`.
    Err(String),
    /// SASL devam isteği (`+ veri`).
    Continue(String),
}

impl Status {
    /// `-ERR` yanıtını domain hatasına çevirir (RFC 3206 yanıt kodları).
    pub(crate) fn into_result(self, context: &str) -> DomainResult<String> {
        match self {
            Self::Ok(text) => Ok(text),
            Self::Continue(text) => Err(DomainError::Validation(format!("POP3 {context}: beklenmeyen devam isteği: {text}"))),
            Self::Err(text) => Err(err_to_domain(context, &text)),
        }
    }
}

/// `-ERR` metnini sınıflandırır: `[AUTH]` kimlik, `[IN-USE]`/`[SYS/TEMP]` geçici.
pub(crate) fn err_to_domain(context: &str, text: &str) -> DomainError {
    let upper = text.to_ascii_uppercase();
    if upper.starts_with("[AUTH]") {
        DomainError::AuthRequired(format!("POP3 {context}: {text}"))
    } else if upper.starts_with("[IN-USE]") || upper.starts_with("[SYS/TEMP]") || upper.starts_with("[LOGIN-DELAY]") {
        DomainError::Network(format!("POP3 {context} (geçici): {text}"))
    } else {
        DomainError::Validation(format!("POP3 {context} reddedildi: {text}"))
    }
}

fn network(text: String) -> DomainError {
    DomainError::Network(text)
}

/// Tek satır okur (CRLF olmadan). Satır sınırı aşılırsa veya bağlantı kapanırsa ağ hatası.
pub(crate) async fn read_line<R: AsyncBufRead + Unpin>(reader: &mut R, timeout: Duration) -> DomainResult<String> {
    let mut raw = Vec::with_capacity(128);
    let read = tokio::time::timeout(
        timeout,
        (&mut *reader)
            .take(u64::try_from(MAX_LINE).unwrap_or(u64::MAX))
            .read_until(b'\n', &mut raw),
    )
    .await
    .map_err(|_| network("POP3 yanıtı zaman aşımı".into()))?
    .map_err(|e| network(format!("POP3 okunamadı: {e}")))?;
    if read == 0 {
        return Err(network("POP3 sunucusu bağlantıyı kapattı".into()));
    }
    if !raw.ends_with(b"\n") {
        return Err(network("POP3 yanıt satırı çok uzun".into()));
    }
    while matches!(raw.last(), Some(b'\n' | b'\r')) {
        raw.pop();
    }
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

/// Durum satırı okur.
pub(crate) async fn read_status<R: AsyncBufRead + Unpin>(reader: &mut R, timeout: Duration) -> DomainResult<Status> {
    let line = read_line(reader, timeout).await?;
    if let Some(rest) = line.strip_prefix("+OK") {
        Ok(Status::Ok(rest.trim_start().to_owned()))
    } else if let Some(rest) = line.strip_prefix("-ERR") {
        Ok(Status::Err(rest.trim_start().to_owned()))
    } else if let Some(rest) = line.strip_prefix('+') {
        Ok(Status::Continue(rest.trim_start().to_owned()))
    } else {
        Err(DomainError::Integrity(format!("POP3 yanıtı tanınmadı: {}", line.chars().take(80).collect::<String>())))
    }
}

/// Kısa çok satırlı yanıtın (CAPA/UIDL/LIST) satırlarını `.` sonlandırıcısına kadar okur.
pub(crate) async fn read_list<R: AsyncBufRead + Unpin>(reader: &mut R, timeout: Duration) -> DomainResult<Vec<String>> {
    let mut lines = Vec::new();
    loop {
        let line = read_line(reader, timeout).await?;
        if line == "." {
            return Ok(lines);
        }
        if lines.len() >= MAX_LIST_LINES {
            return Err(DomainError::Integrity("POP3 listesi çok uzun".into()));
        }
        lines.push(line.strip_prefix('.').map_or(line.clone(), str::to_owned));
    }
}

/// Nokta-çözücü durumu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Undot {
    /// Satır başı.
    LineStart,
    /// Satır başında `.` görüldü.
    Dot,
    /// Satır başında `.\r` görüldü.
    DotCr,
    /// Satır ortası.
    Mid,
}

/// Çok satırlı ileti gövdesini (`RETR`) `writer`'a akıtır: satır başındaki
/// fazladan `.` atılır, `CRLF.CRLF` sonlandırıcısında durulur. Satır uzunluğu
/// sınırsızdır ama bellekte en fazla bir okuma tamponu (+64 KiB çıktı) bulunur.
/// Yazılan bayt sayısını döndürür.
///
/// # Errors
/// Okuma zaman aşımı/kopma [`DomainError::Network`], yazma hatası [`DomainError::Io`].
pub(crate) async fn copy_multiline<R, W>(reader: &mut R, writer: &mut W, timeout: Duration) -> DomainResult<u64>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut state = Undot::LineStart;
    let mut out = Vec::with_capacity(OUT_CHUNK);
    let mut total = 0_u64;
    loop {
        let available = tokio::time::timeout(timeout, reader.fill_buf())
            .await
            .map_err(|_| network("POP3 ileti aktarımı zaman aşımı".into()))?
            .map_err(|e| network(format!("POP3 ileti okunamadı: {e}")))?;
        if available.is_empty() {
            return Err(network("POP3 ileti aktarımı yarıda kesildi".into()));
        }
        let mut consumed = 0;
        let mut finished = false;
        for &byte in available {
            consumed += 1;
            state = match (state, byte) {
                (Undot::LineStart, b'.') => Undot::Dot,
                (Undot::Dot, b'\r') => Undot::DotCr,
                // `.\r\n` (veya hoşgörüyle `.\n`): sonlandırıcı.
                (Undot::DotCr | Undot::Dot, b'\n') => {
                    finished = true;
                    break;
                }
                (Undot::DotCr, other) => {
                    out.push(b'\r');
                    out.push(other);
                    Undot::Mid
                }
                (_, b'\n') => {
                    out.push(b'\n');
                    Undot::LineStart
                }
                (_, other) => {
                    out.push(other);
                    Undot::Mid
                }
            };
        }
        reader.consume(consumed);
        if out.len() >= OUT_CHUNK || finished {
            writer.write_all(&out).await.map_err(|e| DomainError::io("POP3 ileti hedefi", &e))?;
            total += out.len() as u64;
            out.clear();
        }
        if finished {
            return Ok(total);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

    use super::*;

    async fn undot(input: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut reader = tokio::io::BufReader::with_capacity(7, input);
        let mut out = Vec::new();
        copy_multiline(&mut reader, &mut out, Duration::from_secs(1)).await.unwrap();
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).await.unwrap();
        (out, rest)
    }

    #[tokio::test]
    async fn unstuffs_dots_and_stops_at_terminator_across_buffer_boundaries() {
        let (out, rest) = undot(b"Subject: x\r\n\r\n..nokta\r\n.\r\n+OK sonraki\r\n").await;
        assert_eq!(out, b"Subject: x\r\n\r\n.nokta\r\n");
        assert_eq!(rest, b"+OK sonraki\r\n", "sonraki yanıt tüketilmemeli (boru hattı)");
    }

    #[tokio::test]
    async fn empty_body_and_long_lines() {
        let (out, _) = undot(b".\r\n").await;
        assert!(out.is_empty());
        let long = vec![b'a'; 200_000];
        let mut input = long.clone();
        input.extend_from_slice(b"\r\n.\r\n");
        let (out, _) = undot(&input).await;
        assert_eq!(&out[..200_000], &long[..]);
    }

    #[tokio::test]
    async fn truncated_transfer_is_network_error() {
        let mut reader = tokio::io::BufReader::new(&b"Subject: x\r\nyarim"[..]);
        let mut out = Vec::new();
        let result = copy_multiline(&mut reader, &mut out, Duration::from_secs(1)).await;
        assert!(matches!(result, Err(DomainError::Network(_))));
    }

    #[test]
    fn response_codes_are_classified() {
        assert!(matches!(err_to_domain("PASS", "[AUTH] yanlış"), DomainError::AuthRequired(_)));
        assert!(matches!(err_to_domain("PASS", "[IN-USE] kilitli"), DomainError::Network(_)));
        assert!(matches!(err_to_domain("RETR", "yok"), DomainError::Validation(_)));
    }
}
