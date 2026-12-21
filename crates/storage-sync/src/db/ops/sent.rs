//! Başarılı gönderimin ardından iletinin Gönderilmiş Öğeler'e alınması.
//!
//! Kuyruk komutunun tamamlanmasıyla aynı işlemde çalışır: ileti ya hem
//! "gönderildi" işaretlenip Gönderilmiş'e taşınır ya da hiçbiri olmaz. Çökme
//! sonrası iki kez gönderim veya kayıp kopya oluşmaz.

use super::account::folder_account;
use super::queue::insert_command;
use super::{OpContext, thread};
use crate::db::codec::get;
use crate::error::{db_err, json_err};
use rustlook_core::ids::{AccountId, FolderId, MessageId, ThreadId};
use rustlook_core::model::{AppendPayload, NewCommand, OpKind, SendPayload, TargetKind};
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::SqliteConnection;

/// Gönderilen iletiyi yerel Gönderilmiş klasörüne taşır ve gerekiyorsa
/// sunucuya yükleme (`append`) komutu ekler.
pub(super) async fn file_sent(
    conn: &mut SqliteConnection,
    account_id: AccountId,
    message_id: MessageId,
    payload_json: &str,
    ctx: &OpContext,
    events: &mut Vec<SystemEvent>,
) -> DomainResult<()> {
    let payload: SendPayload = serde_json::from_str(payload_json).map_err(json_err("gönderim yükü"))?;
    let Some(sent_folder) = payload.sent_folder else {
        return Ok(());
    };
    if folder_account(conn, sent_folder).await? != account_id {
        return Err(DomainError::Validation("Gönderilmiş klasörü bu hesaba ait değil".into()));
    }
    let previous = sqlx::query("SELECT folder_id FROM messages WHERE id = ?")
        .bind(message_id.as_uuid())
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("gönderilen ileti"))?;
    let Some(previous) = previous else {
        // Kullanıcı gönderim sürerken yerel kopyayı silmiş: sunucu kopyası yine de yüklenebilir.
        return enqueue_append(conn, account_id, message_id, &payload, sent_folder, ctx).await;
    };
    let old_folder = FolderId::from_uuid(get(&previous, "folder_id")?);
    let row = sqlx::query(
        "UPDATE messages SET folder_id = ?1, is_read = 1, is_draft = 0, remote_uid = NULL, remote_id = NULL, \
           revision = revision + 1, updated_at = ?2 WHERE id = ?3 RETURNING thread_id",
    )
    .bind(sent_folder.as_uuid())
    .bind(ctx.now)
    .bind(message_id.as_uuid())
    .fetch_one(&mut *conn)
    .await
    .map_err(db_err("Gönderilmiş'e taşıma"))?;
    let thread_id = ThreadId::from_uuid(get(&row, "thread_id")?);
    if thread::recompute(conn, thread_id).await? {
        events.push(SystemEvent::ThreadChanged { thread_id });
    }
    if old_folder != sent_folder {
        events.push(SystemEvent::FolderChanged {
            folder_id: old_folder,
            inserted: Vec::new(),
            updated: Vec::new(),
            removed: vec![message_id],
        });
    }
    events.push(SystemEvent::FolderChanged {
        folder_id: sent_folder,
        inserted: vec![message_id],
        updated: Vec::new(),
        removed: Vec::new(),
    });
    enqueue_append(conn, account_id, message_id, &payload, sent_folder, ctx).await
}

async fn enqueue_append(
    conn: &mut SqliteConnection,
    account_id: AccountId,
    message_id: MessageId,
    payload: &SendPayload,
    sent_folder: FolderId,
    ctx: &OpContext,
) -> DomainResult<()> {
    if !payload.append_to_server {
        return Ok(());
    }
    let append = AppendPayload {
        folder_id: sent_folder,
        raw_blob: payload.raw_blob,
        size_bytes: payload.size_bytes,
        seen: true,
    };
    let command = NewCommand {
        account_id,
        op_kind: OpKind::Append,
        target_kind: TargetKind::Message,
        target_id: message_id.as_uuid(),
        payload: serde_json::to_value(&append).map_err(json_err("yükleme yükü"))?,
        rollback: None,
        idempotency_key: None,
        coalesce_key: None,
        depends_on: None,
        base_revision: None,
    };
    insert_command(conn, &command, ctx).await?;
    Ok(())
}
