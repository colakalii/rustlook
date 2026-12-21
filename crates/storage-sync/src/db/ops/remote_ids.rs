//! Graph/EWS gibi metin kimlikli sunucular için senkronizasyon işlemleri:
//! kimlikle bayrak/klasör güncelleme, silinenleri kaldırma ve opak imleçler.

use super::account::folder_account;
use super::remote::delete_messages;
use super::{Applied, OpContext, WriteOutcome, thread};
use crate::db::codec::get;
use crate::error::{db_err, json_err};
use rustlook_core::ids::{AccountId, FolderId, MessageId, ThreadId};
use rustlook_core::model::{CursorKind, RemoteItemUpdate};
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::SqliteConnection;
use std::collections::BTreeSet;

/// Kimliği bilinen e-postaların bayraklarını ve klasörünü günceller; yerelde
/// bulunamayan kimlikleri döndürür.
///
/// Graph/EWS `answered`/`forwarded` durumunu temel özelliklerde vermez; bu iki
/// bayrak yerelde olduğu gibi kalır. Bekleyen yerel komutu olan e-postada yerel
/// durum kazanır (komut birazdan sunucuya gidecek).
pub(super) async fn apply_items(
    conn: &mut SqliteConnection,
    account_id: AccountId,
    folder_id: FolderId,
    updates: &[RemoteItemUpdate],
    ctx: &OpContext,
) -> DomainResult<Applied> {
    if folder_account(conn, folder_id).await? != account_id {
        return Err(DomainError::Validation("klasör bu hesaba ait değil".into()));
    }
    let mut missing = Vec::new();
    let mut changed = Vec::new();
    let mut moved_from: Vec<(FolderId, Vec<MessageId>)> = Vec::new();
    let mut threads = BTreeSet::new();
    for update in updates {
        let existing = sqlx::query("SELECT id, folder_id FROM messages WHERE account_id = ? AND remote_id = ?")
            .bind(account_id.as_uuid())
            .bind(&update.remote_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(db_err("kimlikle e-posta arama"))?;
        let Some(existing) = existing else {
            missing.push(update.remote_id.clone());
            continue;
        };
        let old_folder = FolderId::from_uuid(get(&existing, "folder_id")?);
        let row = sqlx::query(
            "UPDATE messages SET is_read = ?1, is_flagged = ?2, is_draft = ?3, folder_id = ?4, \
               revision = revision + 1, updated_at = ?5 \
             WHERE id = ?6 \
               AND (is_read <> ?1 OR is_flagged <> ?2 OR is_draft <> ?3 OR folder_id <> ?4) \
               AND NOT EXISTS (SELECT 1 FROM sync_queue q WHERE q.target_kind = 'message' \
                   AND q.target_id = messages.id AND q.state IN ('pending', 'in_flight', 'failed')) \
             RETURNING id, thread_id",
        )
        .bind(update.flags.read)
        .bind(update.flags.flagged)
        .bind(update.flags.draft)
        .bind(folder_id.as_uuid())
        .bind(ctx.now)
        .bind(get::<uuid::Uuid>(&existing, "id")?)
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("uzak öğe uygulama"))?;
        if let Some(row) = row {
            let id = MessageId::from_uuid(get(&row, "id")?);
            changed.push(id);
            threads.insert(ThreadId::from_uuid(get(&row, "thread_id")?));
            if old_folder != folder_id {
                match moved_from.iter_mut().find(|(f, _)| *f == old_folder) {
                    Some((_, ids)) => ids.push(id),
                    None => moved_from.push((old_folder, vec![id])),
                }
            }
        }
    }
    let mut events = Vec::new();
    for thread_id in threads {
        if thread::recompute(conn, thread_id).await? {
            events.push(SystemEvent::ThreadChanged { thread_id });
        }
    }
    for (old, removed) in moved_from {
        events.push(SystemEvent::FolderChanged {
            folder_id: old,
            inserted: Vec::new(),
            updated: Vec::new(),
            removed,
        });
    }
    if !changed.is_empty() {
        events.push(SystemEvent::FolderChanged {
            folder_id,
            inserted: Vec::new(),
            updated: changed,
            removed: Vec::new(),
        });
    }
    Ok(Applied::new(WriteOutcome::RemoteIds(missing), events))
}

/// Klasörden silinmiş kimlikleri kaldırır; başka klasöre taşınmış olanlara dokunmaz.
pub(super) async fn remove_ids(
    conn: &mut SqliteConnection,
    folder_id: FolderId,
    remote_ids: &[String],
    ctx: &OpContext,
) -> DomainResult<Applied> {
    if remote_ids.is_empty() {
        return Ok(Applied::new(WriteOutcome::Count(0), Vec::new()));
    }
    let json = serde_json::to_string(remote_ids).map_err(json_err("kimlik listesi"))?;
    let rows = sqlx::query(
        "SELECT id, thread_id FROM messages WHERE folder_id = ? AND remote_id IN (SELECT value FROM json_each(?))",
    )
    .bind(folder_id.as_uuid())
    .bind(json)
    .fetch_all(&mut *conn)
    .await
    .map_err(db_err("kimlikle silinecekler"))?;
    let victims = rows
        .iter()
        .map(|row| {
            Ok((
                MessageId::from_uuid(get(row, "id")?),
                ThreadId::from_uuid(get(row, "thread_id")?),
            ))
        })
        .collect::<DomainResult<Vec<_>>>()?;
    delete_messages(conn, folder_id, victims, ctx).await
}

/// İmleci yazar veya (`None`) siler.
pub(super) async fn save_cursor(
    conn: &mut SqliteConnection,
    account_id: AccountId,
    kind: CursorKind,
    resource: uuid::Uuid,
    cursor: Option<&str>,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let result = match cursor {
        Some(cursor) => {
            sqlx::query(
                "INSERT INTO sync_cursors (account_id, resource_kind, resource_id, cursor, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT (account_id, resource_kind, resource_id) \
                 DO UPDATE SET cursor = excluded.cursor, updated_at = excluded.updated_at",
            )
            .bind(account_id.as_uuid())
            .bind(kind.as_str())
            .bind(resource)
            .bind(cursor)
            .bind(ctx.now)
            .execute(&mut *conn)
            .await
        }
        None => {
            sqlx::query("DELETE FROM sync_cursors WHERE account_id = ? AND resource_kind = ? AND resource_id = ?")
                .bind(account_id.as_uuid())
                .bind(kind.as_str())
                .bind(resource)
                .execute(&mut *conn)
                .await
        }
    };
    result.map_err(db_err("senkronizasyon imleci"))?;
    Ok(Applied::new(WriteOutcome::Done, Vec::new()))
}
