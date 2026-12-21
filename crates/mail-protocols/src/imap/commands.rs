//! Çevrimdışı kuyruktaki IMAP komutlarının (bayrak, taşıma, yükleme) sunucuda yürütülmesi.

use super::session::{ANSWERED, FLAGGED, FORWARDED, ImapSession, SEEN, StoreMode};
use rustlook_core::ids::{FolderId, MessageId};
use rustlook_core::model::{
    AppendPayload, CommandResult, LeasedCommand, MovePayload, OpKind, SetFlagsPayload, SyncFolder,
};
use rustlook_core::ports::MailSyncStore;
use rustlook_core::{DomainError, DomainResult};
use std::collections::HashMap;

/// IMAP işçisinin kiraladığı komut türleri.
pub const IMAP_OPS: &[OpKind] = &[OpKind::SetFlags, OpKind::Move, OpKind::Append];

/// Hatanın kuyruk sonucuna çevrilmesi: geçici hatalar yeniden denenir, sunucunun
/// reddi kalıcıdır (yerel değişiklik geri alınır). Kimlik doğrulama hatası
/// kullanıcı müdahalesi bekler; yerel değişiklik korunur.
#[must_use]
pub fn result_for_error(error: &DomainError) -> CommandResult {
    match error {
        DomainError::Validation(_) | DomainError::NotFound { .. } | DomainError::Integrity(_) => {
            CommandResult::PermanentFailure { error: error.to_string() }
        }
        _ => CommandResult::TransientFailure { error: error.to_string() },
    }
}

fn remote_folder(folders: &HashMap<FolderId, SyncFolder>, id: FolderId) -> DomainResult<&str> {
    folders
        .get(&id)
        .and_then(|f| f.remote_id.as_deref())
        .ok_or_else(|| DomainError::Validation(format!("klasör sunucuda yok: {id}")))
}

/// Tek komutun yürütülmesi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Execution {
    /// Kuyruğa bildirilecek sonuç.
    pub result: CommandResult,
    /// Bağlantı koptu: kalan komutlar yeniden bağlandıktan sonra yürütülmeli.
    pub connection_lost: bool,
}

/// Tek komutu yürütür. Her durum bir [`CommandResult`]'tır; ağ hatası ayrıca
/// işaretlenir.
pub async fn execute(
    session: &mut dyn ImapSession,
    store: &dyn MailSyncStore,
    folders: &HashMap<FolderId, SyncFolder>,
    command: &LeasedCommand,
) -> Execution {
    let outcome = match command.op_kind {
        OpKind::SetFlags => set_flags(session, store, folders, command).await,
        OpKind::Move => move_message(session, folders, command).await,
        OpKind::Append => append(session, store, folders, command).await,
        other => Err(DomainError::Validation(format!("IMAP işçisi bu komutu yürütemez: {other:?}"))),
    };
    match outcome {
        Ok(result) => Execution {
            result,
            connection_lost: false,
        },
        Err(error) => Execution {
            connection_lost: matches!(error, DomainError::Network(_)),
            result: result_for_error(&error),
        },
    }
}

async fn set_flags(
    session: &mut dyn ImapSession,
    store: &dyn MailSyncStore,
    folders: &HashMap<FolderId, SyncFolder>,
    command: &LeasedCommand,
) -> DomainResult<CommandResult> {
    let payload: SetFlagsPayload = serde_json::from_value(command.payload.clone())
        .map_err(|e| DomainError::Integrity(format!("bayrak komutu yükü: {e}")))?;
    let location = store.remote_location(MessageId::from_uuid(command.target_id)).await?;
    let Some(uid) = location.remote_uid else {
        // İleti henüz sunucuda değil (ör. taşıması sürüyor): sonra tekrar dene.
        return Ok(CommandResult::TransientFailure {
            error: "iletinin sunucu UID'si henüz bilinmiyor".into(),
        });
    };
    let mailbox = remote_folder(folders, location.folder_id)?;
    session.select(mailbox, None).await?;
    let change = payload.change;
    let mut add = Vec::new();
    let mut remove = Vec::new();
    for (value, flag) in [
        (change.read, SEEN),
        (change.flagged, FLAGGED),
        (change.answered, ANSWERED),
        (change.forwarded, FORWARDED),
    ] {
        match value {
            Some(true) => add.push(flag),
            Some(false) => remove.push(flag),
            None => {}
        }
    }
    session.store_flags(&[uid], StoreMode::Add, &add).await?;
    session.store_flags(&[uid], StoreMode::Remove, &remove).await?;
    Ok(CommandResult::Succeeded {
        new_remote_uid: None,
        new_remote_id: None,
    })
}

async fn move_message(
    session: &mut dyn ImapSession,
    folders: &HashMap<FolderId, SyncFolder>,
    command: &LeasedCommand,
) -> DomainResult<CommandResult> {
    let payload: MovePayload = serde_json::from_value(command.payload.clone())
        .map_err(|e| DomainError::Integrity(format!("taşıma komutu yükü: {e}")))?;
    let Some(uid) = payload.from_remote_uid else {
        return Ok(CommandResult::PermanentFailure {
            error: "kaynak iletinin sunucu UID'si yok".into(),
        });
    };
    let source = remote_folder(folders, payload.from_folder)?;
    let target = remote_folder(folders, payload.to_folder)?;
    session.select(source, None).await?;
    let new_uid = session.move_message(uid, target).await?;
    Ok(CommandResult::Succeeded {
        new_remote_uid: new_uid,
        new_remote_id: None,
    })
}

/// Gönderilen iletinin kopyasını sunucudaki klasöre yükler. İleti blob
/// deposundan akış olarak okunur.
async fn append(
    session: &mut dyn ImapSession,
    store: &dyn MailSyncStore,
    folders: &HashMap<FolderId, SyncFolder>,
    command: &LeasedCommand,
) -> DomainResult<CommandResult> {
    let payload: AppendPayload = serde_json::from_value(command.payload.clone())
        .map_err(|e| DomainError::Integrity(format!("yükleme komutu yükü: {e}")))?;
    let mailbox = remote_folder(folders, payload.folder_id)?;
    let message = store.open_blob(payload.raw_blob).await?;
    let flags: &[&str] = if payload.seen { &[SEEN] } else { &[] };
    let new_uid = session.append(mailbox, flags, payload.size_bytes, message).await?;
    // Kullanıcı bu arada iletiyi başka klasöre taşıdıysa UID o klasöre ait
    // olmaz; bağlanmaz (sonraki senkronizasyon Message-ID ile eşler).
    let still_there = match store.remote_location(MessageId::from_uuid(command.target_id)).await {
        Ok(location) => location.folder_id == payload.folder_id,
        Err(DomainError::NotFound { .. }) => false,
        Err(error) => return Err(error),
    };
    Ok(CommandResult::Succeeded {
        new_remote_uid: new_uid.filter(|_| still_there),
        new_remote_id: None,
    })
}
