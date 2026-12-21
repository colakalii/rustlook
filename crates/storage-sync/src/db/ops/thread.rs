//! Konuşma (thread) ataması ve toplu alanların yeniden hesaplanması.
//!
//! Atama sırası: sunucunun konuşma kimliği → `In-Reply-To`/`References` ile
//! bilinen ebeveynler → bu e-postayı referans veren (daha önce gelmiş) çocuklar.
//! Birden fazla konuşma eşleşirse en eskisinde (UUIDv7 sırası) birleştirilir.

use crate::error::db_err;
use rustlook_core::ids::{AccountId, ThreadId};
use rustlook_core::model::{NewMessage, normalize_subject};
use rustlook_core::DomainResult;
use sqlx::{Row, SqliteConnection};

/// `Message-ID` değerini karşılaştırma biçimine getirir: boşluk ve `<>` atılır.
pub(crate) fn normalize_message_id(value: &str) -> Option<String> {
    let trimmed = value.trim().trim_start_matches('<').trim_end_matches('>').trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn thread_id_from(row: &sqlx::sqlite::SqliteRow, column: &'static str) -> DomainResult<ThreadId> {
    let id: uuid::Uuid = row.try_get(column).map_err(db_err("thread_id"))?;
    Ok(ThreadId::from_uuid(id))
}

/// Yeni e-posta için konuşmayı bulur veya oluşturur.
pub(super) async fn assign_thread(
    conn: &mut SqliteConnection,
    account_id: AccountId,
    message: &NewMessage,
) -> DomainResult<ThreadId> {
    let mut candidates: Vec<ThreadId> = Vec::new();

    if let Some(conversation) = message.remote_conversation_id.as_deref() {
        let row = sqlx::query("SELECT id FROM threads WHERE account_id = ? AND remote_conversation_id = ?")
            .bind(account_id.as_uuid())
            .bind(conversation)
            .fetch_optional(&mut *conn)
            .await
            .map_err(db_err("konuşma arama"))?;
        if let Some(row) = row {
            candidates.push(thread_id_from(&row, "id")?);
        }
    }

    for parent in message
        .in_reply_to
        .iter()
        .chain(message.references.iter())
        .filter_map(|r| normalize_message_id(r))
    {
        let rows = sqlx::query("SELECT thread_id FROM messages WHERE account_id = ? AND message_id_header = ?")
            .bind(account_id.as_uuid())
            .bind(parent)
            .fetch_all(&mut *conn)
            .await
            .map_err(db_err("ebeveyn arama"))?;
        for row in &rows {
            candidates.push(thread_id_from(row, "thread_id")?);
        }
    }

    if let Some(own) = message.message_id_header.as_deref().and_then(normalize_message_id) {
        let rows = sqlx::query(
            "SELECT DISTINCT m.thread_id FROM message_references r JOIN messages m ON m.id = r.message_id \
             WHERE r.ref_message_id = ? AND m.account_id = ?",
        )
        .bind(own)
        .bind(account_id.as_uuid())
        .fetch_all(&mut *conn)
        .await
        .map_err(db_err("çocuk arama"))?;
        for row in &rows {
            candidates.push(thread_id_from(row, "thread_id")?);
        }
    }

    candidates.sort_unstable();
    candidates.dedup();
    let mut iter = candidates.into_iter();
    let Some(keep) = iter.next() else {
        return create_thread(conn, account_id, message).await;
    };
    for other in iter {
        merge_into(conn, keep, other).await?;
    }
    Ok(keep)
}

async fn create_thread(conn: &mut SqliteConnection, account_id: AccountId, message: &NewMessage) -> DomainResult<ThreadId> {
    let id = ThreadId::new();
    let root = if message.in_reply_to.is_none() && message.references.is_empty() {
        message.message_id_header.as_deref().and_then(normalize_message_id)
    } else {
        message
            .references
            .first()
            .or(message.in_reply_to.as_ref())
            .and_then(|r| normalize_message_id(r))
    };
    sqlx::query(
        "INSERT INTO threads (id, account_id, remote_conversation_id, root_message_id_header, \
         subject_normalized, first_message_at, last_message_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id.as_uuid())
    .bind(account_id.as_uuid())
    .bind(message.remote_conversation_id.as_deref())
    .bind(root)
    .bind(normalize_subject(&message.subject))
    .bind(message.received_at)
    .bind(message.received_at)
    .execute(&mut *conn)
    .await
    .map_err(db_err("konuşma oluşturma"))?;
    Ok(id)
}

/// `other` konuşmasının e-postalarını `keep`'e taşır ve `other`'ı siler.
async fn merge_into(conn: &mut SqliteConnection, keep: ThreadId, other: ThreadId) -> DomainResult<()> {
    sqlx::query("UPDATE messages SET thread_id = ? WHERE thread_id = ?")
        .bind(keep.as_uuid())
        .bind(other.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err("konuşma birleştirme"))?;
    sqlx::query(
        "UPDATE threads SET remote_conversation_id = COALESCE(remote_conversation_id, \
         (SELECT remote_conversation_id FROM threads WHERE id = ?2)) WHERE id = ?1",
    )
    .bind(keep.as_uuid())
    .bind(other.as_uuid())
    .execute(&mut *conn)
    .await
    .map_err(db_err("konuşma birleştirme"))?;
    sqlx::query("DELETE FROM threads WHERE id = ?")
        .bind(other.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err("konuşma birleştirme"))?;
    Ok(())
}

/// Toplu alanları e-postalardan yeniden hesaplar; e-postası kalmayan konuşmayı siler.
/// Konuşma hâlâ varsa `true` (silinmiş veya birleştirilmişse `false`).
pub(super) async fn recompute(conn: &mut SqliteConnection, thread: ThreadId) -> DomainResult<bool> {
    let deleted = sqlx::query(
        "DELETE FROM threads WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM messages WHERE thread_id = ?1)",
    )
    .bind(thread.as_uuid())
    .execute(&mut *conn)
    .await
    .map_err(db_err("boş konuşma silme"))?;
    if deleted.rows_affected() > 0 {
        return Ok(false);
    }
    let updated = sqlx::query(
        "UPDATE threads SET \
           message_count   = (SELECT count(*) FROM messages WHERE thread_id = ?1 AND is_pending_delete = 0), \
           unread_count    = (SELECT count(*) FROM messages WHERE thread_id = ?1 AND is_pending_delete = 0 AND is_read = 0), \
           has_attachments = COALESCE((SELECT max(has_attachments) FROM messages WHERE thread_id = ?1 AND is_pending_delete = 0), 0), \
           is_flagged      = COALESCE((SELECT max(is_flagged) FROM messages WHERE thread_id = ?1 AND is_pending_delete = 0), 0), \
           first_message_at = COALESCE((SELECT min(received_at) FROM messages WHERE thread_id = ?1), first_message_at), \
           last_message_at  = COALESCE((SELECT max(received_at) FROM messages WHERE thread_id = ?1), last_message_at), \
           revision = revision + 1 \
         WHERE id = ?1",
    )
    .bind(thread.as_uuid())
    .execute(&mut *conn)
    .await
    .map_err(db_err("konuşma toplamları"))?;
    // Aynı partide başka bir konuşmaya birleştirilip silinmiş olabilir:
    // hesaplanacak bir şey kalmamıştır (birleşilen konuşma ayrıca hesaplanır).
    Ok(updated.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use super::normalize_message_id;

    #[test]
    fn message_id_normalization() {
        assert_eq!(normalize_message_id(" <abc@x.org> ").as_deref(), Some("abc@x.org"));
        assert_eq!(normalize_message_id("abc@x.org").as_deref(), Some("abc@x.org"));
        assert_eq!(normalize_message_id(" <> "), None);
    }
}
