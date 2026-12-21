//! Akışlı `APPEND`: ileti blob deposundan okunup senkron literal olarak
//! sunucuya yazılır; bellekte en fazla bir tampon (64 KiB) bulunur.
//!
//! async-imap'in `append` yöntemi içeriği `&[u8]` olarak istediğinden komut
//! ham gönderilir, sunucunun `+` devam yanıtı beklenir ve literal doğrudan alttaki
//! akışa yazılır.

use super::client::RawSession;
use async_imap::imap_proto::rfc4315::UidSetMember;
use async_imap::imap_proto::{RequestId, Response, ResponseCode, Status};
use rustlook_core::ports::BoxedAsyncRead;
use rustlook_core::{DomainError, DomainResult};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const COPY_BUFFER: usize = 64 * 1024;

/// `APPEND` sonucu.
pub(super) struct AppendOutcome {
    /// Sonuç; sunucu `APPENDUID` verdiyse yeni UID.
    pub(super) result: DomainResult<Option<u32>>,
    /// Bağlantı artık güvenilir değil (literal yarım kaldı veya ağ hatası).
    pub(super) poisoned: bool,
}

fn network(text: String) -> DomainError {
    DomainError::Network(text)
}

/// `APPEND` sırasında ilgilenilen yanıtlar.
enum Event {
    /// `+` devam isteği.
    Continue,
    /// Bu komutun etiketli sonucu.
    Done {
        ok: bool,
        bye: bool,
        text: Option<String>,
        uid: Option<u32>,
    },
    /// Etiketsiz veya ilgisiz yanıt.
    Other,
}

async fn next_event(session: &mut RawSession, tag: &RequestId, timeout: Duration) -> DomainResult<Event> {
    let response = tokio::time::timeout(timeout, session.read_response())
        .await
        .map_err(|_| network("IMAP APPEND: yanıt zaman aşımı".into()))?
        .map_err(|e| network(format!("IMAP APPEND: {e}")))?
        .ok_or_else(|| network("IMAP APPEND: bağlantı kapandı".into()))?;
    Ok(match response.parsed() {
        Response::Continue { .. } => Event::Continue,
        Response::Done { tag: done, status, outcome } if done == tag => Event::Done {
            ok: matches!(status, Status::Ok),
            bye: matches!(status, Status::Bye),
            text: outcome.information.as_deref().map(str::to_owned),
            uid: match &outcome.code {
                Some(ResponseCode::AppendUid(_, uids)) => uids.first().map(|member| match member {
                    UidSetMember::Uid(uid) => *uid,
                    UidSetMember::UidRange(range) => *range.start(),
                }),
                _ => None,
            },
        },
        _ => Event::Other,
    })
}

fn source_err(error: std::io::Error) -> DomainError {
    DomainError::Io {
        context: "APPEND kaynağı",
        kind: error.kind(),
        message: error.to_string(),
    }
}

fn rejected(bye: bool, text: Option<&str>) -> DomainError {
    let text = text.unwrap_or_default();
    if bye {
        network(format!("IMAP APPEND: sunucu bağlantıyı kapattı: {text}"))
    } else {
        DomainError::Validation(format!("IMAP APPEND reddedildi: {text}"))
    }
}

/// `APPEND` komutunu akışlı literal ile çalıştırır.
pub(super) async fn append_streaming(
    session: &mut RawSession,
    command: &str,
    size: u64,
    mut message: BoxedAsyncRead,
    timeout: Duration,
) -> AppendOutcome {
    let id = match session.run_command(command).await {
        Ok(id) => id,
        Err(error) => {
            return AppendOutcome {
                result: Err(super::client::imap_err("APPEND")(error)),
                poisoned: true,
            };
        }
    };
    // 1. Devam isteği (`+`) ya da erken ret (ör. kota, TRYCREATE).
    loop {
        match next_event(session, &id, timeout).await {
            Ok(Event::Continue) => break,
            Ok(Event::Done { bye, text, .. }) => {
                return AppendOutcome {
                    result: Err(rejected(bye, text.as_deref())),
                    poisoned: bye,
                };
            }
            Ok(Event::Other) => {}
            Err(error) => return AppendOutcome { result: Err(error), poisoned: true },
        }
    }
    // 2. Literal: tam olarak `size` bayt, ardından CRLF.
    if let Err(error) = copy_literal(session, &mut message, size, timeout).await {
        return AppendOutcome { result: Err(error), poisoned: true };
    }
    // 3. Etiketli sonuç.
    loop {
        match next_event(session, &id, timeout).await {
            Ok(Event::Done { ok: true, uid, .. }) => {
                return AppendOutcome { result: Ok(uid), poisoned: false };
            }
            Ok(Event::Done { bye, text, .. }) => {
                return AppendOutcome {
                    result: Err(rejected(bye, text.as_deref())),
                    poisoned: bye,
                };
            }
            Ok(Event::Continue | Event::Other) => {}
            Err(error) => return AppendOutcome { result: Err(error), poisoned: true },
        }
    }
}

async fn copy_literal(
    session: &mut RawSession,
    message: &mut BoxedAsyncRead,
    size: u64,
    timeout: Duration,
) -> DomainResult<()> {
    let io = session.get_mut();
    let mut buffer = vec![0u8; COPY_BUFFER];
    let mut remaining = size;
    while remaining > 0 {
        let want = usize::try_from(remaining).unwrap_or(usize::MAX).min(buffer.len());
        let chunk = buffer
            .get_mut(..want)
            .ok_or_else(|| DomainError::Integrity("APPEND tampon sınırı".into()))?;
        let read = message
            .read(chunk)
            .await
            .map_err(source_err)?;
        if read == 0 {
            return Err(DomainError::Integrity(format!(
                "APPEND: ileti bildirilen boyuttan {remaining} bayt kısa"
            )));
        }
        let data = chunk
            .get(..read)
            .ok_or_else(|| DomainError::Integrity("APPEND tampon sınırı".into()))?;
        tokio::time::timeout(timeout, io.write_all(data))
            .await
            .map_err(|_| network("IMAP APPEND: yazma zaman aşımı".into()))?
            .map_err(|e| network(format!("IMAP APPEND: {e}")))?;
        remaining -= read as u64;
    }
    let mut probe = [0u8; 1];
    let extra = message
        .read(&mut probe)
        .await
        .map_err(source_err)?;
    if extra != 0 {
        return Err(DomainError::Integrity("APPEND: ileti bildirilen boyuttan uzun".into()));
    }
    tokio::time::timeout(timeout, async {
        io.write_all(b"\r\n").await?;
        io.flush().await
    })
    .await
    .map_err(|_| network("IMAP APPEND: yazma zaman aşımı".into()))?
    .map_err(|e| network(format!("IMAP APPEND: {e}")))
}
