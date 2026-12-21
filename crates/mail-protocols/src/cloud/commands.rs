//! Kuyruk komutlarının (bayrak, taşıma, gönderim) metin kimlikli servislerde
//! yürütülmesi.

use crate::imap::commands::result_for_error;
use crate::smtp::{Envelope, SmtpTransport};
use rustlook_core::ids::{FolderId, MessageId};
use rustlook_core::model::{CommandResult, LeasedCommand, MovePayload, OpKind, SendPayload, SetFlagsPayload, SyncFolder};
use rustlook_core::ports::{BoxedAsyncRead, MailSyncStore};
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashMap;

/// Bulut işçisinin kiraladığı komutlar (gönderim dahil: SMTP işçisi gerekmez).
pub const CLOUD_OPS: &[OpKind] = &[OpKind::SetFlags, OpKind::Move, OpKind::Send];

/// Servisin öğe işlemleri.
#[async_trait::async_trait]
pub trait ItemCommands: Send + Sync + 'static {
    /// Bayrakları değiştirir.
    async fn set_flags(&self, item_id: &str, change: &rustlook_core::model::FlagChange) -> DomainResult<()>;

    /// Taşır; hedefteki kimliği döndürür.
    async fn move_item(&self, item_id: &str, destination_folder_id: &str) -> DomainResult<String>;

    /// Ham MIME iletisini gönderir ve sunucuda Gönderilmiş Öğeler'e kaydeder.
    async fn send(&self, message: BoxedAsyncRead, size: u64) -> DomainResult<()>;

    /// Servisin MIME gönderim sınırı (bayt); daha büyük iletiler varsa SMTP
    /// yedeğiyle gönderilir. Varsayılan: sınır yok.
    fn mime_send_limit(&self) -> Option<u64> {
        None
    }
}

fn remote_folder(folders: &HashMap<FolderId, SyncFolder>, id: FolderId) -> DomainResult<&str> {
    folders
        .get(&id)
        .and_then(|f| f.remote_id.as_deref())
        .ok_or_else(|| DomainError::Validation(format!("klasör sunucuda yok: {id}")))
}

/// Tek komutun sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Execution {
    /// Kuyruğa bildirilecek sonuç.
    pub result: CommandResult,
    /// Kimlik doğrulama gerekli: işçi durmalı (komut geçici hatayla bırakılır).
    pub auth_required: Option<String>,
}

/// Tek komutu yürütür; her durum bir [`CommandResult`]'tır.
pub async fn execute(
    service: &dyn ItemCommands,
    store: &dyn MailSyncStore,
    folders: &HashMap<FolderId, SyncFolder>,
    command: &LeasedCommand,
) -> Execution {
    execute_with(service, store, folders, command, None).await
}

/// [`execute`]; servisin MIME sınırını aşan iletiler için SMTP yedeğiyle
/// (Graph ~3 MB sınırı → Exchange Online SMTP AUTH).
pub async fn execute_with(
    service: &dyn ItemCommands,
    store: &dyn MailSyncStore,
    folders: &HashMap<FolderId, SyncFolder>,
    command: &LeasedCommand,
    large_send: Option<&dyn SmtpTransport>,
) -> Execution {
    let outcome = match command.op_kind {
        OpKind::SetFlags => set_flags(service, store, command).await,
        OpKind::Move => move_item(service, store, folders, command).await,
        OpKind::Send => send(service, store, command, large_send).await,
        other => Err(DomainError::Validation(format!("bu hesap türü komutu yürütemez: {other:?}"))),
    };
    match outcome {
        Ok(result) => Execution {
            result,
            auth_required: None,
        },
        Err(DomainError::AuthRequired(message)) => Execution {
            result: CommandResult::TransientFailure { error: message.clone() },
            auth_required: Some(message),
        },
        Err(error) => Execution {
            result: result_for_error(&error),
            auth_required: None,
        },
    }
}

async fn item_id(store: &dyn MailSyncStore, command: &LeasedCommand) -> DomainResult<Option<String>> {
    Ok(store.remote_location(MessageId::from_uuid(command.target_id)).await?.remote_id)
}

const fn succeeded(new_remote_id: Option<String>) -> CommandResult {
    CommandResult::Succeeded {
        new_remote_uid: None,
        new_remote_id,
    }
}

async fn set_flags(service: &dyn ItemCommands, store: &dyn MailSyncStore, command: &LeasedCommand) -> DomainResult<CommandResult> {
    let payload: SetFlagsPayload = serde_json::from_value(command.payload.clone())
        .map_err(|e| DomainError::Integrity(format!("bayrak komutu yükü: {e}")))?;
    let Some(id) = item_id(store, command).await? else {
        return Ok(CommandResult::TransientFailure {
            error: "iletinin sunucu kimliği henüz bilinmiyor".into(),
        });
    };
    service.set_flags(&id, &payload.change).await?;
    Ok(succeeded(None))
}

async fn move_item(
    service: &dyn ItemCommands,
    store: &dyn MailSyncStore,
    folders: &HashMap<FolderId, SyncFolder>,
    command: &LeasedCommand,
) -> DomainResult<CommandResult> {
    let payload: MovePayload = serde_json::from_value(command.payload.clone())
        .map_err(|e| DomainError::Integrity(format!("taşıma komutu yükü: {e}")))?;
    let Some(id) = item_id(store, command).await? else {
        return Ok(CommandResult::PermanentFailure {
            error: "iletinin sunucu kimliği yok".into(),
        });
    };
    let target = remote_folder(folders, payload.to_folder)?;
    let new_id = service.move_item(&id, target).await?;
    Ok(succeeded((new_id != id).then_some(new_id)))
}

async fn send(
    service: &dyn ItemCommands,
    store: &dyn MailSyncStore,
    command: &LeasedCommand,
    large_send: Option<&dyn SmtpTransport>,
) -> DomainResult<CommandResult> {
    let payload: SendPayload = serde_json::from_value(command.payload.clone())
        .map_err(|e| DomainError::Integrity(format!("gönderim yükü: {e}")))?;
    if let (Some(limit), Some(smtp)) = (service.mime_send_limit(), large_send)
        && payload.size_bytes > limit
    {
        // Bcc zarfta: ham ileti başlıksız gider.
        let envelope = Envelope {
            from: payload.envelope_from.clone(),
            recipients: payload.recipients.clone(),
            dsn: payload.dsn,
            envelope_id: None,
        };
        let message = store.open_blob(payload.raw_blob).await?;
        let report = smtp.send(&envelope, payload.size_bytes, message).await?;
        if !report.rejected.is_empty() {
            tracing::warn!(rejected = ?report.rejected, "SMTP yedeği: bazı alıcılar reddedildi");
        }
        return Ok(succeeded(None));
    }
    let message = store.open_blob(payload.raw_blob).await?;
    let (message, size) = with_bcc_header(message, payload.size_bytes, &payload.bcc)?;
    service.send(message, size).await?;
    Ok(succeeded(None))
}

/// MIME ile gönderen servisler için gizli alıcıları `Bcc:` başlığı olarak
/// iletinin başına ekler (sunucu başlığı alıcılara iletmeden çıkarır).
///
/// # Errors
/// Adres satır sonu, virgül veya açılı parantez içeriyorsa (başlık enjeksiyonu).
pub fn with_bcc_header(message: BoxedAsyncRead, size: u64, bcc: &[String]) -> DomainResult<(BoxedAsyncRead, u64)> {
    if bcc.is_empty() {
        return Ok((message, size));
    }
    for address in bcc {
        let valid = !address.is_empty()
            && address.contains('@')
            && !address.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, ',' | '<' | '>' | ';'));
        if !valid {
            return Err(DomainError::Validation(format!("geçersiz Bcc adresi: {address:?}")));
        }
    }
    let header = format!("Bcc: {}\r\n", bcc.join(", "));
    let length = header.len() as u64;
    let reader = tokio::io::AsyncReadExt::chain(std::io::Cursor::new(header.into_bytes()), message);
    Ok((Box::pin(reader), size + length))
}

#[cfg(test)]
mod large_send_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

    use super::*;
    use crate::smtp::SendReport;
    use crate::test_support::Harness;
    use rustlook_core::ids::CommandId;
    use rustlook_core::model::TargetKind;
    use std::sync::Mutex;
    use tokio::io::AsyncReadExt;

    /// Sınırı 10 bayt olan sahte servis.
    struct Tiny(Mutex<u32>);

    #[async_trait::async_trait]
    impl ItemCommands for Tiny {
        async fn set_flags(&self, _: &str, _: &rustlook_core::model::FlagChange) -> DomainResult<()> {
            Ok(())
        }
        async fn move_item(&self, id: &str, _: &str) -> DomainResult<String> {
            Ok(id.to_owned())
        }
        async fn send(&self, _: BoxedAsyncRead, _: u64) -> DomainResult<()> {
            *self.0.lock().unwrap() += 1;
            Ok(())
        }
        fn mime_send_limit(&self) -> Option<u64> {
            Some(10)
        }
    }

    #[derive(Default)]
    struct Smtp(Mutex<Vec<(Envelope, Vec<u8>)>>);

    #[async_trait::async_trait]
    impl SmtpTransport for Smtp {
        async fn send(&self, envelope: &Envelope, _: u64, mut message: BoxedAsyncRead) -> DomainResult<SendReport> {
            let mut raw = Vec::new();
            message.read_to_end(&mut raw).await.unwrap();
            self.0.lock().unwrap().push((envelope.clone(), raw));
            Ok(SendReport { accepted: envelope.recipients.clone(), rejected: Vec::new(), bytes: 0, server_reply: "250".into() })
        }
    }

    fn command(blob: rustlook_core::model::BlobHash, size: u64) -> LeasedCommand {
        let payload = SendPayload {
            raw_blob: blob,
            size_bytes: size,
            envelope_from: "ben@ornek.com".into(),
            recipients: vec!["a@x.com".into(), "gizli@x.com".into()],
            dsn: None,
            sent_folder: None,
            append_to_server: false,
            bcc: vec!["gizli@x.com".into()],
        };
        LeasedCommand {
            id: CommandId::new(),
            account_id: rustlook_core::ids::AccountId::new(),
            op_kind: OpKind::Send,
            target_kind: TargetKind::Message,
            target_id: rustlook_core::ids::MessageId::new().as_uuid(),
            payload: serde_json::to_value(payload).unwrap(),
            idempotency_key: "k".into(),
            attempt: 1,
            lease_expires_at: 0,
        }
    }

    #[tokio::test]
    async fn oversized_message_goes_through_smtp_fallback() {
        let h = Harness::new().await;
        let raw = b"Subject: buyuk\r\n\r\ngovde govde govde\r\n".to_vec();
        let blob = h.storage.store_blob(std::io::Cursor::new(raw.clone())).await.unwrap();
        let service = Tiny(Mutex::new(0));
        let smtp = Smtp::default();
        let store = h.store();
        let folders = HashMap::new();

        let size = u64::try_from(raw.len()).unwrap();
        let done = execute_with(&service, store.as_ref(), &folders, &command(blob.hash, size), Some(&smtp)).await;
        assert!(matches!(done.result, CommandResult::Succeeded { .. }), "{:?}", done.result);
        let sent = smtp.0.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0.recipients, vec!["a@x.com".to_owned(), "gizli@x.com".to_owned()]);
        assert_eq!(sent[0].1, raw, "Bcc başlığı SMTP'de eklenmemeli");
        assert_eq!(*service.0.lock().unwrap(), 0);

        // Sınır altı veya yedek yoksa servis kullanılır.
        execute_with(&service, store.as_ref(), &folders, &command(blob.hash, 5), Some(&smtp)).await;
        execute(&service, store.as_ref(), &folders, &command(blob.hash, size)).await;
        assert_eq!(*service.0.lock().unwrap(), 2);
        assert_eq!(smtp.0.lock().unwrap().len(), 1);
    }
}
