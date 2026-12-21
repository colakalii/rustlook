//! Sunucudan gelen senkronizasyon durumunu uygulayan işlemler: klasör durumu,
//! `UIDVALIDITY` sıfırlaması, uzak bayrak değişiklikleri ve silinen UID'ler.

use super::account::folder_account;
use super::{Applied, OpContext, WriteOutcome, thread};
use crate::db::codec::{get, to_i64};
use crate::error::db_err;
use rustlook_core::ids::{FolderId, MessageId, ThreadId};
use rustlook_core::model::{FolderSyncState, RemoteFlagUpdate};
use rustlook_core::{DomainResult, SystemEvent};
use sqlx::SqliteConnection;
use std::collections::BTreeSet;

/// Klasörün IMAP senkronizasyon durumunu yazar.
pub(super) async fn save_folder_state(
    conn: &mut SqliteConnection,
    folder_id: FolderId,
    state: FolderSyncState,
) -> DomainResult<Applied> {
    folder_account(conn, folder_id).await?;
    let modseq = state.highest_modseq.map(|m| to_i64(m, "highest_modseq")).transpose()?;
    sqlx::query(
        "UPDATE folders SET uid_validity = ?1, uid_next = ?2, highest_modseq = ?3, \
         last_synced_at = COALESCE(?4, last_synced_at) WHERE id = ?5",
    )
    .bind(state.uid_validity)
    .bind(state.uid_next)
    .bind(modseq)
    .bind(state.last_synced_at)
    .bind(folder_id.as_uuid())
    .execute(&mut *conn)
    .await
    .map_err(db_err("klasör senkronizasyon durumu"))?;
    Ok(Applied::new(WriteOutcome::Done, Vec::new()))
}

/// UID'li e-postaların kimliklerini ve konuşmalarını seçer.
async fn select_by_uids(
    conn: &mut SqliteConnection,
    folder_id: FolderId,
    uids: Option<&[u32]>,
) -> DomainResult<Vec<(MessageId, ThreadId)>> {
    let rows = match uids {
        None => {
            sqlx::query("SELECT id, thread_id FROM messages WHERE folder_id = ? AND remote_uid IS NOT NULL")
                .bind(folder_id.as_uuid())
                .fetch_all(&mut *conn)
                .await
        }
        Some(uids) => {
            let json = serde_json::to_string(uids).map_err(crate::error::json_err("UID listesi"))?;
            sqlx::query(
                "SELECT id, thread_id FROM messages WHERE folder_id = ? \
                 AND remote_uid IN (SELECT value FROM json_each(?))",
            )
            .bind(folder_id.as_uuid())
            .bind(json)
            .fetch_all(&mut *conn)
            .await
        }
    }
    .map_err(db_err("UID ile e-posta arama"))?;
    rows.iter()
        .map(|row| {
            Ok((
                MessageId::from_uuid(get(row, "id")?),
                ThreadId::from_uuid(get(row, "thread_id")?),
            ))
        })
        .collect()
}

/// E-postaları siler, bekleyen komutlarını iptal eder ve konuşmaları yeniden hesaplar.
pub(super) async fn delete_messages(
    conn: &mut SqliteConnection,
    folder_id: FolderId,
    victims: Vec<(MessageId, ThreadId)>,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let mut removed = Vec::with_capacity(victims.len());
    let mut threads = BTreeSet::new();
    for (id, thread_id) in victims {
        sqlx::query(
            "UPDATE sync_queue SET state = 'cancelled', completed_at = ?1, updated_at = ?1 \
             WHERE target_kind = 'message' AND target_id = ?2 AND state IN ('pending', 'failed')",
        )
        .bind(ctx.now)
        .bind(id.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err("silinen e-postanın komutları"))?;
        sqlx::query("DELETE FROM messages WHERE id = ?")
            .bind(id.as_uuid())
            .execute(&mut *conn)
            .await
            .map_err(db_err("e-posta silme"))?;
        threads.insert(thread_id);
        removed.push(id);
    }
    let mut events = Vec::new();
    for thread_id in threads {
        if thread::recompute(conn, thread_id).await? {
            events.push(SystemEvent::ThreadChanged { thread_id });
        }
    }
    let count = removed.len() as u64;
    if !removed.is_empty() {
        let account_id = folder_account(conn, folder_id).await?;
        events.push(SystemEvent::FolderChanged {
            folder_id,
            inserted: Vec::new(),
            updated: Vec::new(),
            removed,
        });
        events.push(SystemEvent::SearchDocumentsDirty {
            account_id: Some(account_id),
        });
    }
    Ok(Applied::new(WriteOutcome::Count(count), events))
}

/// `UIDVALIDITY` değişti: UID'li tüm e-postalar ve klasör durumu silinir.
/// Yerelde oluşturulmuş (UID'siz) e-postalar korunur.
pub(super) async fn reset_folder(conn: &mut SqliteConnection, folder_id: FolderId, ctx: &OpContext) -> DomainResult<Applied> {
    let victims = select_by_uids(conn, folder_id, None).await?;
    let applied = delete_messages(conn, folder_id, victims, ctx).await?;
    sqlx::query("UPDATE folders SET uid_validity = NULL, uid_next = NULL, highest_modseq = NULL WHERE id = ?")
        .bind(folder_id.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err("klasör durumu sıfırlama"))?;
    Ok(applied)
}

/// Sunucuda silinmiş UID'leri yerelden kaldırır.
pub(super) async fn remove_remote(
    conn: &mut SqliteConnection,
    folder_id: FolderId,
    uids: &[u32],
    ctx: &OpContext,
) -> DomainResult<Applied> {
    if uids.is_empty() {
        return Ok(Applied::new(WriteOutcome::Count(0), Vec::new()));
    }
    let victims = select_by_uids(conn, folder_id, Some(uids)).await?;
    delete_messages(conn, folder_id, victims, ctx).await
}

/// Sunucudaki bayrak değişikliklerini uygular. Bekleyen yerel komutu olan
/// e-postada yerel değer kazanır (komut birazdan sunucuya gidecek).
pub(super) async fn apply_remote_flags(
    conn: &mut SqliteConnection,
    folder_id: FolderId,
    updates: &[RemoteFlagUpdate],
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let mut changed = Vec::new();
    let mut threads = BTreeSet::new();
    for update in updates {
        let modseq = update.modseq.map(|m| to_i64(m, "modseq")).transpose()?;
        let row = sqlx::query(
            "UPDATE messages SET is_read = ?1, is_flagged = ?2, is_answered = ?3, is_forwarded = ?4, \
               is_draft = ?5, modseq = COALESCE(?6, modseq), revision = revision + 1, updated_at = ?7 \
             WHERE folder_id = ?8 AND remote_uid = ?9 \
               AND (is_read <> ?1 OR is_flagged <> ?2 OR is_answered <> ?3 OR is_forwarded <> ?4 OR is_draft <> ?5) \
               AND NOT EXISTS (SELECT 1 FROM sync_queue q WHERE q.target_kind = 'message' \
                   AND q.target_id = messages.id AND q.state IN ('pending', 'in_flight', 'failed')) \
             RETURNING id, thread_id",
        )
        .bind(update.flags.read)
        .bind(update.flags.flagged)
        .bind(update.flags.answered)
        .bind(update.flags.forwarded)
        .bind(update.flags.draft)
        .bind(modseq)
        .bind(ctx.now)
        .bind(folder_id.as_uuid())
        .bind(update.uid)
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("uzak bayrak uygulama"))?;
        if let Some(row) = row {
            changed.push(MessageId::from_uuid(get(&row, "id")?));
            threads.insert(ThreadId::from_uuid(get(&row, "thread_id")?));
        }
    }
    let mut events = Vec::new();
    for thread_id in threads {
        if thread::recompute(conn, thread_id).await? {
            events.push(SystemEvent::ThreadChanged { thread_id });
        }
    }
    let count = changed.len() as u64;
    if !changed.is_empty() {
        events.push(SystemEvent::FolderChanged {
            folder_id,
            inserted: Vec::new(),
            updated: changed,
            removed: Vec::new(),
        });
    }
    Ok(Applied::new(WriteOutcome::Count(count), events))
}
