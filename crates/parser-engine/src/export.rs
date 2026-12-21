//! Dışa aktarma biçimleri: `.mbox` (mboxrd) ve `.eml`, akışla.
//!
//! İletiler hiçbir zaman bütünüyle belleğe alınmaz: kaynak okuyucudan satır
//! satır okunup hedefe yazılır. mboxrd kaçışı (`^>*From ` satırlarına bir `>`
//! eklenmesi) tersinirdir; satır sonları (CRLF/LF) olduğu gibi korunur ki
//! S/MIME imzaları bozulmasın.

use chrono::DateTime;
use rustlook_core::{DomainError, DomainResult};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

/// Tek satırın en fazla uzunluğu; daha uzun satırlar parça parça kopyalanır.
const MAX_LINE: u64 = 64 * 1024;

fn io_err(context: &'static str) -> impl Fn(std::io::Error) -> DomainError {
    move |e| DomainError::Io { context, kind: e.kind(), message: e.to_string() }
}

/// mboxrd yazıcısı.
#[derive(Debug)]
pub struct MboxWriter<W> {
    out: W,
    messages: u64,
}

impl<W: AsyncWrite + Unpin> MboxWriter<W> {
    /// Yeni yazıcı.
    pub const fn new(out: W) -> Self {
        Self { out, messages: 0 }
    }

    /// İletiyi ekler. `sender` ayırıcı satırdaki adres (boşluksuz), `date_ms` alınma zamanı.
    ///
    /// # Errors
    /// G/Ç hatası.
    pub async fn append(&mut self, message: impl AsyncRead + Unpin, sender: Option<&str>, date_ms: i64) -> DomainResult<u64> {
        let sender: String = sender.unwrap_or("MAILER-DAEMON").chars().filter(|c| !c.is_whitespace()).collect();
        let sender = if sender.is_empty() { "MAILER-DAEMON".to_owned() } else { sender };
        let date = DateTime::from_timestamp_millis(date_ms).map_or_else(|| "Thu Jan  1 00:00:00 1970".to_owned(), |d| d.format("%a %b %e %H:%M:%S %Y").to_string());
        let separator = format!("From {sender} {date}\n");
        self.out.write_all(separator.as_bytes()).await.map_err(io_err("mbox yazma"))?;
        let mut reader = BufReader::new(message);
        let mut line = Vec::with_capacity(256);
        let mut written = 0_u64;
        let mut at_line_start = true;
        let mut last_byte = b'\n';
        loop {
            line.clear();
            let n = (&mut reader).take(MAX_LINE).read_until(b'\n', &mut line).await.map_err(io_err("ileti okuma"))?;
            if n == 0 {
                break;
            }
            if at_line_start && is_from_line(&line) {
                self.out.write_all(b">").await.map_err(io_err("mbox yazma"))?;
            }
            self.out.write_all(&line).await.map_err(io_err("mbox yazma"))?;
            written += n as u64;
            last_byte = line.last().copied().unwrap_or(b'\n');
            at_line_start = last_byte == b'\n';
        }
        if last_byte != b'\n' {
            self.out.write_all(b"\n").await.map_err(io_err("mbox yazma"))?;
        }
        self.out.write_all(b"\n").await.map_err(io_err("mbox yazma"))?;
        self.messages += 1;
        Ok(written)
    }

    /// Yazılan ileti sayısı.
    #[must_use]
    pub const fn messages(&self) -> u64 {
        self.messages
    }

    /// Tamponu boşaltır ve hedefi döndürür.
    ///
    /// # Errors
    /// G/Ç hatası.
    pub async fn finish(mut self) -> DomainResult<W> {
        self.out.flush().await.map_err(io_err("mbox yazma"))?;
        Ok(self.out)
    }
}

/// `^>*From ` satırı mı (mboxrd).
fn is_from_line(line: &[u8]) -> bool {
    let rest = line.iter().position(|b| *b != b'>').and_then(|i| line.get(i..)).unwrap_or_default();
    rest.starts_with(b"From ")
}

/// İletiyi `.eml` olarak (olduğu gibi) kopyalar.
///
/// # Errors
/// G/Ç hatası.
pub async fn write_eml(mut message: impl AsyncRead + Unpin, out: &mut (impl AsyncWrite + Unpin)) -> DomainResult<u64> {
    let n = tokio::io::copy(&mut message, out).await.map_err(io_err("eml yazma"))?;
    out.flush().await.map_err(io_err("eml yazma"))?;
    Ok(n)
}

/// Dosya adı için güvenli metin (Windows yasak karakterleri ve denetim karakterleri atılır).
#[must_use]
pub fn safe_file_name(name: &str, max_chars: usize) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c })
        .collect::<String>()
        .trim()
        .trim_end_matches('.')
        .chars()
        .take(max_chars)
        .collect();
    if cleaned.is_empty() { "adsız".to_owned() } else { cleaned }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mboxrd_escapes_from_lines() -> DomainResult<()> {
        let mut writer = MboxWriter::new(Vec::new());
        writer.append(&b"Subject: a\r\n\r\nFrom here\r\n>From there\r\nson"[..], Some("deniz@ornek.com"), 0).await?;
        writer.append(&b"Subject: b\n\nok\n"[..], None, 1_799_042_400_000).await?;
        assert_eq!(writer.messages(), 2);
        let out = String::from_utf8(writer.finish().await?).unwrap_or_default();
        assert_eq!(
            out,
            "From deniz@ornek.com Thu Jan  1 00:00:00 1970\nSubject: a\r\n\r\n>From here\r\n>>From there\r\nson\n\n\
             From MAILER-DAEMON Mon Jan  4 06:00:00 2027\nSubject: b\n\nok\n\n"
        );
        assert_eq!(safe_file_name("a/b:c?. ", 10), "a_b_c_");
        Ok(())
    }
}
