//! EWS'te ileti içeriği (`MimeContent`) SOAP içinde base64 metin olarak gelir
//! ve gider. Büyük ekli iletiler belleğe alınmasın diye:
//!
//! - İndirme: HTTP akışı taranır, `<t:MimeContent ...>` açılışından sonra
//!   gelen base64 karakterleri parça parça çözülüp hedefe yazılır. Önündeki
//!   küçük kısım (en fazla 1 MiB) hata yanıtlarını okumak için tutulur.
//! - Gönderim: istek gövdesi zarf başı + akış halinde base64 + zarf sonu olarak üretilir.

use super::soap;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use bytes::Bytes;
use futures::{Stream, StreamExt};
use rustlook_core::ports::BoxedAsyncRead;
use rustlook_core::{DomainError, DomainResult};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};

const PREFIX_LIMIT: usize = 1024 * 1024;
const MARKER: &[u8] = b"MimeContent";
/// Çözülecek base64 bloğu (4'ün katı).
const DECODE_BLOCK: usize = 64 * 1024;
/// Gönderimde okunan ham blok (3'ün katı).
const ENCODE_BLOCK: usize = 48 * 1024;

enum Phase {
    /// `MimeContent` açılışı aranıyor; o ana kadarki baytlar tutulur.
    Seek(Vec<u8>),
    /// base64 gövdesi akıyor; 4'e tamamlanmamış artık karakterler tutulur.
    Body(Vec<u8>),
    /// `</...MimeContent>` görüldü.
    Done,
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Biriken base64 karakterlerinden tam blokları çözüp yazar.
async fn flush_base64<W: AsyncWrite + Unpin + ?Sized>(pending: &mut Vec<u8>, writer: &mut W, all: bool) -> DomainResult<u64> {
    let usable = if all { pending.len() } else { pending.len() / 4 * 4 };
    if usable == 0 {
        return Ok(0);
    }
    let decoded = BASE64
        .decode(pending.get(..usable).unwrap_or_default())
        .map_err(|e| DomainError::Integrity(format!("EWS MimeContent base64 bozuk: {e}")))?;
    pending.drain(..usable);
    writer
        .write_all(&decoded)
        .await
        .map_err(|e| DomainError::io("EWS MIME hedefi", &e))?;
    Ok(decoded.len() as u64)
}

/// base64 gövdesinin bir parçasını işler; içerik bittiyse `true`.
async fn feed<W: AsyncWrite + Unpin + ?Sized>(pending: &mut Vec<u8>, input: &[u8], writer: &mut W, written: &mut u64) -> DomainResult<bool> {
    let end = input.iter().position(|&b| b == b'<');
    let take = input.get(..end.unwrap_or(input.len())).unwrap_or_default();
    pending.extend(take.iter().filter(|b| !b.is_ascii_whitespace()));
    if end.is_some() {
        *written += flush_base64(pending, writer, true).await?;
        return Ok(true);
    }
    if pending.len() >= DECODE_BLOCK {
        *written += flush_base64(pending, writer, false).await?;
    }
    Ok(false)
}

/// Yanıt akışındaki `MimeContent` içeriğini çözerek `writer`'a yazar;
/// yazılan bayt sayısını döndürür. İçerik yoksa yanıt bir hata olarak okunur.
pub(crate) async fn extract_mime<S, W>(mut stream: S, writer: &mut W) -> DomainResult<u64>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
    W: AsyncWrite + Unpin + ?Sized,
{
    let mut phase = Phase::Seek(Vec::new());
    let mut written = 0_u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| DomainError::Network(format!("EWS MIME indirme: {e}")))?;
        let next = match &mut phase {
            Phase::Seek(prefix) => {
                prefix.extend_from_slice(&chunk);
                let opening = find(prefix, MARKER)
                    .and_then(|at| prefix.get(at..)?.iter().position(|&b| b == b'>').map(|close| at + close + 1));
                match opening {
                    None if prefix.len() > PREFIX_LIMIT => {
                        return Err(DomainError::Integrity("EWS yanıtında MimeContent bulunamadı".into()));
                    }
                    None => None,
                    // `<t:MimeContent/>`: boş içerik.
                    Some(body_start) if prefix.get(body_start.saturating_sub(2)) == Some(&b'/') => Some(Phase::Done),
                    Some(body_start) => {
                        let mut pending = Vec::with_capacity(DECODE_BLOCK + 4);
                        let rest = prefix.get(body_start..).unwrap_or_default();
                        if feed(&mut pending, rest, writer, &mut written).await? {
                            Some(Phase::Done)
                        } else {
                            Some(Phase::Body(pending))
                        }
                    }
                }
            }
            Phase::Body(pending) => feed(pending, &chunk, writer, &mut written).await?.then_some(Phase::Done),
            Phase::Done => None,
        };
        if let Some(next) = next {
            phase = next;
        }
        if matches!(phase, Phase::Done) {
            break;
        }
    }
    match phase {
        Phase::Done => {
            writer.flush().await.map_err(|e| DomainError::io("EWS MIME hedefi", &e))?;
            Ok(written)
        }
        Phase::Seek(prefix) => {
            let root = soap::parse(&String::from_utf8_lossy(&prefix))?;
            soap::response_message(&root)?;
            Err(DomainError::Integrity("EWS GetItem yanıtında MimeContent yok".into()))
        }
        Phase::Body(_) => Err(DomainError::Network("EWS MIME aktarımı yarıda kesildi".into())),
    }
}

/// `head` + base64(`reader`) + `tail` olarak akan istek gövdesi.
pub(crate) fn streaming_body(head: String, reader: BoxedAsyncRead, tail: String) -> reqwest::Body {
    let middle = futures::stream::try_unfold((reader, false), |(mut reader, finished)| async move {
        if finished {
            return Ok::<_, std::io::Error>(None);
        }
        let mut buffer = vec![0_u8; ENCODE_BLOCK];
        let mut filled = 0;
        while filled < ENCODE_BLOCK {
            let Some(rest) = buffer.get_mut(filled..) else { break };
            let read = reader.read(rest).await?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        if filled == 0 {
            return Ok(None);
        }
        let encoded = BASE64.encode(buffer.get(..filled).unwrap_or_default());
        Ok(Some((Bytes::from(encoded), (reader, filled < ENCODE_BLOCK))))
    });
    let head = futures::stream::once(async move { Ok::<_, std::io::Error>(Bytes::from(head)) });
    let tail = futures::stream::once(async move { Ok::<_, std::io::Error>(Bytes::from(tail)) });
    reqwest::Body::wrap_stream(head.chain(middle).chain(tail))
}
