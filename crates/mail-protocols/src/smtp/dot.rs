//! `DATA` gövdesinin akış halinde hazırlanması: satır sonları CRLF'ye
//! çevrilir, nokta ile başlayan satırlar çiftlenir (RFC 5321 §4.5.2) ve
//! sonlandırıcı `CRLF.CRLF` eklenir. İleti hiçbir zaman bütün olarak
//! belleğe alınmaz.

use rustlook_core::{DomainError, DomainResult};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const CHUNK: usize = 64 * 1024;

/// Kodlayıcı durumu (parça sınırları arasında korunur).
#[derive(Debug, Clone, Copy)]
struct State {
    line_start: bool,
    prev_cr: bool,
}

fn encode_chunk(state: &mut State, input: &[u8], out: &mut Vec<u8>) {
    for &byte in input {
        match byte {
            b'\n' => {
                if !state.prev_cr {
                    out.push(b'\r');
                }
                out.push(b'\n');
                state.line_start = true;
                state.prev_cr = false;
                continue;
            }
            b'.' if state.line_start => out.extend_from_slice(b".."),
            other => out.push(other),
        }
        state.prev_cr = byte == b'\r';
        state.line_start = false;
    }
}

/// `reader`'ı kodlayarak `writer`'a akıtır; yazılan ham ileti baytlarını döndürür.
/// Her yazma `write_timeout` ile sınırlıdır (yavaş/takılmış bağlantı).
///
/// # Errors
/// Okuma hatası [`DomainError::Io`]; yazma hatası veya zaman aşımı [`DomainError::Network`].
pub async fn write_data<R, W>(reader: &mut R, writer: &mut W, write_timeout: Duration) -> DomainResult<u64>
where
    R: AsyncRead + Unpin + ?Sized,
    W: AsyncWrite + Unpin + ?Sized,
{
    let mut state = State {
        line_start: true,
        prev_cr: false,
    };
    let mut input = vec![0_u8; CHUNK];
    let mut output = Vec::with_capacity(CHUNK + CHUNK / 8);
    let mut total = 0_u64;
    loop {
        let n = reader
            .read(&mut input)
            .await
            .map_err(|e| DomainError::io("gönderilecek ileti", &e))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        output.clear();
        encode_chunk(&mut state, input.get(..n).unwrap_or_default(), &mut output);
        send(writer, &output, write_timeout).await?;
    }
    let terminator: &[u8] = if state.line_start { b".\r\n" } else { b"\r\n.\r\n" };
    send(writer, terminator, write_timeout).await?;
    tokio::time::timeout(write_timeout, writer.flush())
        .await
        .map_err(|_| DomainError::Network("SMTP DATA yazma zaman aşımı".into()))?
        .map_err(|e| DomainError::Network(format!("SMTP DATA: {e}")))?;
    Ok(total)
}

async fn send<W: AsyncWrite + Unpin + ?Sized>(writer: &mut W, data: &[u8], timeout: Duration) -> DomainResult<()> {
    tokio::time::timeout(timeout, writer.write_all(data))
        .await
        .map_err(|_| DomainError::Network("SMTP DATA yazma zaman aşımı".into()))?
        .map_err(|e| DomainError::Network(format!("SMTP DATA: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn encode(input: &[u8], read_size: usize) -> Vec<u8> {
        // Küçük okuma parçalarıyla sınır durumlarını zorla.
        let mut reader = tokio_util::io::StreamReader::new(futures::stream::iter(
            input
                .chunks(read_size)
                .map(|c| Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(c)))
                .collect::<Vec<_>>(),
        ));
        let mut out = Vec::new();
        write_data(&mut reader, &mut out, Duration::from_secs(5)).await.ok();
        out
    }

    #[tokio::test]
    async fn stuffs_dots_and_normalizes_line_endings_across_chunks() {
        let input = b"Subject: x\n\n.hidden\r\n..two\nlast.line\n.";
        let expected: &[u8] = b"Subject: x\r\n\r\n..hidden\r\n...two\r\nlast.line\r\n..\r\n.\r\n";
        for size in [1, 2, 3, 7, 1024] {
            assert_eq!(encode(input, size).await, expected, "parça boyu {size}");
        }
    }

    #[tokio::test]
    async fn empty_and_crlf_terminated_input() {
        assert_eq!(encode(b"", 4).await, b".\r\n");
        assert_eq!(encode(b"a\r\n", 4).await, b"a\r\n.\r\n");
    }
}
