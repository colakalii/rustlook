//! Not işlemleri.

use super::dirty;
use crate::db::ops::{Applied, OpContext, WriteOutcome};
use crate::error::db_err;
use rustlook_core::ids::{AccountId, NoteId};
use rustlook_core::model::NoteRecord;
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::SqliteConnection;

/// Not gövdesi üst sınırı (zengin metin; görseller blob olarak tutulmalı).
pub(crate) const MAX_NOTE_BYTES: usize = 1024 * 1024;

pub(in crate::db::ops) async fn save_note(conn: &mut SqliteConnection, note: &NoteRecord, ctx: &OpContext) -> DomainResult<Applied> {
    if note.body.len() > MAX_NOTE_BYTES {
        return Err(DomainError::Validation("not gövdesi 1 MB'ı aşamaz".into()));
    }
    let revision: i64 = sqlx::query_scalar(
        "INSERT INTO notes (id, account_id, remote_id, title, body_format, body, color, is_pinned, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9) \
         ON CONFLICT (id) DO UPDATE SET remote_id = excluded.remote_id, title = excluded.title, \
             body_format = excluded.body_format, body = excluded.body, color = excluded.color, \
             is_pinned = excluded.is_pinned, revision = notes.revision + 1, updated_at = excluded.updated_at \
         WHERE notes.account_id IS excluded.account_id \
         RETURNING revision",
    )
    .bind(note.id.as_uuid())
    .bind(note.account_id.map(|a| a.as_uuid()))
    .bind(note.remote_id.as_deref())
    .bind(note.title.trim())
    .bind(note.format.as_str())
    .bind(&note.body)
    .bind(note.color.as_deref())
    .bind(note.is_pinned)
    .bind(ctx.now)
    .fetch_optional(&mut *conn)
    .await
    .map_err(db_err("not kaydetme"))?
    .ok_or_else(|| DomainError::Validation("not başka bir hesaba ait".into()))?;
    Ok(Applied::new(
        WriteOutcome::Count(u64::try_from(revision).unwrap_or(0)),
        vec![SystemEvent::NotesChanged { account_id: note.account_id }, dirty(note.account_id)],
    ))
}

pub(in crate::db::ops) async fn delete_note(conn: &mut SqliteConnection, id: NoteId) -> DomainResult<Applied> {
    let row: Option<Option<uuid::Uuid>> = sqlx::query_scalar("DELETE FROM notes WHERE id = ? RETURNING account_id")
        .bind(id.as_uuid())
        .fetch_optional(&mut *conn)
        .await
        .map_err(db_err("not silme"))?;
    let Some(account) = row else {
        return Ok(Applied::new(WriteOutcome::Count(0), Vec::new()));
    };
    let account = account.map(AccountId::from_uuid);
    Ok(Applied::new(WriteOutcome::Count(1), vec![SystemEvent::NotesChanged { account_id: account }, dirty(account)]))
}
