//! E-posta işlemleri: senkronizasyon girişi (idempotent UPSERT) ve kullanıcının
//! yerel değişiklikleri (bayrak, taşıma) + kuyruğa ekleme.

use super::account::folder_account;
use super::{Applied, OpContext, WriteOutcome, queue, thread};
use crate::db::codec::{get, get_flags, to_i64};
use crate::error::{db_err, json_err};
use crate::queue::{
    MovePayload, MoveRollback, SetFlagsPayload, SetFlagsRollback, flags_coalesce_key, move_coalesce_key,
};
use rustlook_core::ids::{AccountId, AttachmentId, FolderId, MessageId, ThreadId};
use rustlook_core::model::{
    BodyState, FlagChange, MessageFlags, NewCommand, NewMessage, OpKind, RecipientKind, TargetKind,
};
use rustlook_core::{DomainError, DomainResult, SystemEvent};
use sqlx::SqliteConnection;
use std::collections::BTreeSet;

/// E-postanın yerel değişiklik işlemleri için gereken durumu.
pub(super) struct MessageState {
    pub(super) account_id: AccountId,
    pub(super) folder_id: FolderId,
    pub(super) thread_id: ThreadId,
    pub(super) remote_uid: Option<u32>,
    pub(super) flags: MessageFlags,
    pub(super) revision: i64,
}

pub(super) async fn load_state(conn: &mut SqliteConnection, id: MessageId) -> DomainResult<Option<MessageState>> {
    let row = sqlx::query(
        "SELECT account_id, folder_id, thread_id, remote_uid, revision, is_read, is_flagged, is_answered, \
         is_forwarded, is_draft FROM messages WHERE id = ?",
    )
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
    .await
    .map_err(db_err("e-posta okuma"))?;
    let Some(row) = row else { return Ok(None) };
    let remote_uid: Option<i64> = get(&row, "remote_uid")?;
    Ok(Some(MessageState {
        account_id: AccountId::from_uuid(get(&row, "account_id")?),
        folder_id: FolderId::from_uuid(get(&row, "folder_id")?),
        thread_id: ThreadId::from_uuid(get(&row, "thread_id")?),
        remote_uid: remote_uid.and_then(|u| u32::try_from(u).ok()),
        flags: get_flags(&row)?,
        revision: get(&row, "revision")?,
    }))
}

async fn require_state(conn: &mut SqliteConnection, id: MessageId) -> DomainResult<MessageState> {
    load_state(conn, id).await?.ok_or_else(|| DomainError::NotFound {
        entity: "message",
        id: id.to_string(),
    })
}

pub(super) async fn write_flags(
    conn: &mut SqliteConnection,
    id: MessageId,
    flags: MessageFlags,
    ctx: &OpContext,
) -> DomainResult<()> {
    sqlx::query(
        "UPDATE messages SET is_read = ?1, is_flagged = ?2, is_answered = ?3, is_forwarded = ?4, \
         revision = revision + 1, updated_at = ?5 WHERE id = ?6",
    )
    .bind(flags.read)
    .bind(flags.flagged)
    .bind(flags.answered)
    .bind(flags.forwarded)
    .bind(ctx.now)
    .bind(id.as_uuid())
    .execute(&mut *conn)
    .await
    .map_err(db_err("bayrak yazma"))?;
    Ok(())
}

pub(super) async fn write_location(
    conn: &mut SqliteConnection,
    id: MessageId,
    folder: FolderId,
    remote_uid: Option<u32>,
    ctx: &OpContext,
) -> DomainResult<()> {
    sqlx::query(
        "UPDATE messages SET folder_id = ?1, remote_uid = ?2, revision = revision + 1, updated_at = ?3 WHERE id = ?4",
    )
    .bind(folder.as_uuid())
    .bind(remote_uid)
    .bind(ctx.now)
    .bind(id.as_uuid())
    .execute(&mut *conn)
    .await
    .map_err(db_err("konum yazma"))?;
    Ok(())
}

async fn has_pending_commands(conn: &mut SqliteConnection, id: MessageId) -> DomainResult<bool> {
    let row = sqlx::query(
        "SELECT 1 FROM sync_queue WHERE target_kind = 'message' AND target_id = ? \
         AND state IN ('pending', 'in_flight', 'failed') LIMIT 1",
    )
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
    .await
    .map_err(db_err("bekleyen komut denetimi"))?;
    Ok(row.is_some())
}

/// Sunucu kimliğiyle (UID veya remote_id) eşleşen mevcut e-posta.
///
/// UID ile bulunamazsa ve aynı klasörde UID'si henüz bilinmeyen (yerelde
/// taşınmış, `MOVE` komutu sonuçlanmamış) aynı `Message-ID`'li bir e-posta
/// varsa o döndürülür: taşınan e-posta hedefte ikinci kez oluşmaz, yeni UID
/// ona bağlanır.
async fn find_existing(
    conn: &mut SqliteConnection,
    account_id: AccountId,
    folder_id: FolderId,
    message: &NewMessage,
) -> DomainResult<Option<MessageId>> {
    let row = if let Some(uid) = message.remote_uid {
        let by_uid = sqlx::query("SELECT id FROM messages WHERE folder_id = ? AND remote_uid = ?")
            .bind(folder_id.as_uuid())
            .bind(uid)
            .fetch_optional(&mut *conn)
            .await
            .map_err(db_err("mevcut e-posta arama"))?;
        match (by_uid, message.message_id_header.as_deref().and_then(thread::normalize_message_id)) {
            (Some(row), _) => Ok(Some(row)),
            (None, Some(header)) => {
                sqlx::query(
                    "SELECT id FROM messages WHERE folder_id = ? AND remote_uid IS NULL \
                     AND message_id_header = ? ORDER BY created_at LIMIT 1",
                )
                .bind(folder_id.as_uuid())
                .bind(header)
                .fetch_optional(&mut *conn)
                .await
            }
            (None, None) => Ok(None),
        }
    } else if let Some(remote_id) = message.remote_id.as_deref() {
        let by_id = sqlx::query("SELECT id FROM messages WHERE account_id = ? AND remote_id = ?")
            .bind(account_id.as_uuid())
            .bind(remote_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(db_err("mevcut e-posta arama"))?;
        match (by_id, message.message_id_header.as_deref().and_then(thread::normalize_message_id)) {
            (Some(row), _) => Ok(Some(row)),
            // Yerelde oluşturulup sunucuya henüz bağlanmamış kopya (ör. gönderilen
            // iletinin Gönderilmiş Öğeler'deki yerel kopyası): yeni kimlik ona bağlanır.
            (None, Some(header)) => {
                sqlx::query(
                    "SELECT id FROM messages WHERE folder_id = ? AND remote_uid IS NULL AND remote_id IS NULL \
                     AND message_id_header = ? ORDER BY created_at LIMIT 1",
                )
                .bind(folder_id.as_uuid())
                .bind(header)
                .fetch_optional(&mut *conn)
                .await
            }
            (None, None) => Ok(None),
        }
    } else {
        return Ok(None);
    }
    .map_err(db_err("mevcut e-posta arama"))?;
    row.map(|r| get::<uuid::Uuid>(&r, "id").map(MessageId::from_uuid)).transpose()
}

const fn body_rank(state: BodyState) -> u8 {
    match state {
        BodyState::Headers => 0,
        BodyState::Partial => 1,
        BodyState::Full => 2,
    }
}

/// Sunucudan gelen e-postaları uygular. Aynı partiyi tekrar uygulamak güvenlidir.
pub(super) async fn ingest(
    conn: &mut SqliteConnection,
    account_id: AccountId,
    folder_id: FolderId,
    messages: Vec<NewMessage>,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    if folder_account(conn, folder_id).await? != account_id {
        return Err(DomainError::Validation("klasör bu hesaba ait değil".into()));
    }
    let mut applied = Vec::with_capacity(messages.len());
    let mut inserted = Vec::new();
    let mut updated = Vec::new();
    let mut threads = BTreeSet::new();

    for message in &messages {
        if let Some(existing) = find_existing(conn, account_id, folder_id, message).await? {
            update_from_server(conn, existing, message, ctx).await?;
            let state = require_state(conn, existing).await?;
            threads.insert(state.thread_id);
            updated.push(existing);
            applied.push(existing);
        } else {
            let thread_id = thread::assign_thread(conn, account_id, message).await?;
            insert_message(conn, account_id, folder_id, thread_id, message, ctx).await?;
            threads.insert(thread_id);
            inserted.push(message.id);
            applied.push(message.id);
        }
    }

    let mut events = Vec::new();
    for thread_id in threads {
        if thread::recompute(conn, thread_id).await? {
            events.push(SystemEvent::ThreadChanged { thread_id });
        }
    }
    if !inserted.is_empty() || !updated.is_empty() {
        events.push(SystemEvent::FolderChanged {
            folder_id,
            inserted: inserted.clone(),
            updated,
            removed: Vec::new(),
        });
    }
    if !inserted.is_empty() {
        events.push(SystemEvent::MessagesIngested {
            account_id,
            message_ids: inserted,
        });
        events.push(SystemEvent::SearchDocumentsDirty {
            account_id: Some(account_id),
        });
    }
    Ok(Applied::new(WriteOutcome::Messages(applied), events))
}

/// Sunucu tarafı alanları günceller. Çatışma kuralı: e-postanın kuyrukta bekleyen
/// yerel komutu varsa bayraklarda yerel kazanır (komut birazdan sunucuya gidecek).
async fn update_from_server(
    conn: &mut SqliteConnection,
    id: MessageId,
    message: &NewMessage,
    ctx: &OpContext,
) -> DomainResult<()> {
    let keep_local_flags = has_pending_commands(conn, id).await?;
    let modseq = message.modseq.map(|m| to_i64(m, "modseq")).transpose()?;
    sqlx::query(
        "UPDATE messages SET \
           modseq = COALESCE(?1, modseq), \
           remote_uid = COALESCE(remote_uid, ?14), \
           remote_id = COALESCE(remote_id, ?15), \
           is_read      = CASE WHEN ?2 THEN is_read      ELSE ?3 END, \
           is_flagged   = CASE WHEN ?2 THEN is_flagged   ELSE ?4 END, \
           is_answered  = CASE WHEN ?2 THEN is_answered  ELSE ?5 END, \
           is_forwarded = CASE WHEN ?2 THEN is_forwarded ELSE ?6 END, \
           raw_blob_hash       = COALESCE(?7, raw_blob_hash), \
           body_text_blob_hash = COALESCE(?8, body_text_blob_hash), \
           body_html_blob_hash = COALESCE(?9, body_html_blob_hash), \
           body_state = CASE WHEN ?10 > (CASE body_state WHEN 'full' THEN 2 WHEN 'partial' THEN 1 ELSE 0 END) \
                             THEN ?11 ELSE body_state END, \
           revision = revision + 1, updated_at = ?12 \
         WHERE id = ?13",
    )
    .bind(modseq)
    .bind(keep_local_flags)
    .bind(message.flags.read)
    .bind(message.flags.flagged)
    .bind(message.flags.answered)
    .bind(message.flags.forwarded)
    .bind(message.raw_blob.map(|h| h.as_bytes().to_vec()))
    .bind(message.body_text_blob.map(|h| h.as_bytes().to_vec()))
    .bind(message.body_html_blob.map(|h| h.as_bytes().to_vec()))
    .bind(i64::from(body_rank(message.body_state)))
    .bind(message.body_state.as_str())
    .bind(ctx.now)
    .bind(id.as_uuid())
    .bind(message.remote_uid)
    .bind(message.remote_id.as_deref())
    .execute(&mut *conn)
    .await
    .map_err(db_err("e-posta güncelleme"))?;
    Ok(())
}

async fn insert_message(
    conn: &mut SqliteConnection,
    account_id: AccountId,
    folder_id: FolderId,
    thread_id: ThreadId,
    message: &NewMessage,
    ctx: &OpContext,
) -> DomainResult<()> {
    let has_attachments = message.attachments.iter().any(|a| !a.inline);
    sqlx::query(
        "INSERT INTO messages (id, account_id, folder_id, thread_id, remote_uid, remote_id, modseq, \
         message_id_header, in_reply_to, subject, snippet, from_name, from_address, sent_at, received_at, \
         size_bytes, is_read, is_flagged, is_answered, is_forwarded, is_draft, has_attachments, importance, \
         body_state, raw_blob_hash, body_text_blob_hash, body_html_blob_hash, created_at, updated_at, list_unsubscribe) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, \
                 ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?28, ?29)",
    )
    .bind(message.id.as_uuid())
    .bind(account_id.as_uuid())
    .bind(folder_id.as_uuid())
    .bind(thread_id.as_uuid())
    .bind(message.remote_uid)
    .bind(message.remote_id.as_deref())
    .bind(message.modseq.map(|m| to_i64(m, "modseq")).transpose()?)
    .bind(message.message_id_header.as_deref().and_then(thread::normalize_message_id))
    .bind(message.in_reply_to.as_deref().and_then(thread::normalize_message_id))
    .bind(&message.subject)
    .bind(&message.snippet)
    .bind(message.from.as_ref().and_then(|f| f.name.as_deref()))
    .bind(message.from.as_ref().map(|f| f.address.as_str()))
    .bind(message.sent_at)
    .bind(message.received_at)
    .bind(to_i64(message.size_bytes, "size_bytes")?)
    .bind(message.flags.read)
    .bind(message.flags.flagged)
    .bind(message.flags.answered)
    .bind(message.flags.forwarded)
    .bind(message.flags.draft)
    .bind(has_attachments)
    .bind(message.importance.as_str())
    .bind(message.body_state.as_str())
    .bind(message.raw_blob.map(|h| h.as_bytes().to_vec()))
    .bind(message.body_text_blob.map(|h| h.as_bytes().to_vec()))
    .bind(message.body_html_blob.map(|h| h.as_bytes().to_vec()))
    .bind(ctx.now)
    .bind(message.list_unsubscribe.as_deref().map(|v| v.chars().take(2_000).collect::<String>()))
    .execute(&mut *conn)
    .await
    .map_err(db_err("e-posta ekleme"))?;

    // References + In-Reply-To (çocuk→ebeveyn eşlemesi için tek tabloda).
    let mut refs: Vec<String> = message
        .references
        .iter()
        .filter_map(|r| thread::normalize_message_id(r))
        .collect();
    if let Some(parent) = message.in_reply_to.as_deref().and_then(thread::normalize_message_id)
        && !refs.contains(&parent)
    {
        refs.push(parent);
    }
    for (position, reference) in refs.iter().enumerate() {
        sqlx::query("INSERT INTO message_references (message_id, position, ref_message_id) VALUES (?, ?, ?)")
            .bind(message.id.as_uuid())
            .bind(to_i64(position as u64, "position")?)
            .bind(reference)
            .execute(&mut *conn)
            .await
            .map_err(db_err("referans ekleme"))?;
    }

    let recipients = message
        .from
        .iter()
        .map(|from| (RecipientKind::From, from))
        .chain(message.recipients.iter().map(|(kind, address)| (*kind, address)));
    let mut positions = std::collections::HashMap::<RecipientKind, i64>::new();
    for (kind, address) in recipients {
        let position = positions.entry(kind).or_insert(0);
        sqlx::query(
            "INSERT INTO message_recipients (message_id, kind, position, display_name, address, address_normalized) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(message.id.as_uuid())
        .bind(kind.as_str())
        .bind(*position)
        .bind(address.name.as_deref())
        .bind(&address.address)
        .bind(address.normalized())
        .execute(&mut *conn)
        .await
        .map_err(db_err("alıcı ekleme"))?;
        *position += 1;
    }

    for attachment in &message.attachments {
        sqlx::query(
            "INSERT INTO attachments (id, message_id, blob_hash, mime_part_path, filename, content_type, \
             content_id, disposition, size_bytes) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(AttachmentId::new().as_uuid())
        .bind(message.id.as_uuid())
        .bind(attachment.blob.map(|h| h.as_bytes().to_vec()))
        .bind(&attachment.mime_part_path)
        .bind(attachment.filename.as_deref())
        .bind(&attachment.content_type)
        .bind(attachment.content_id.as_deref())
        .bind(if attachment.inline { "inline" } else { "attachment" })
        .bind(to_i64(attachment.size_bytes, "size_bytes")?)
        .execute(&mut *conn)
        .await
        .map_err(db_err("ek ekleme"))?;
    }
    Ok(())
}

/// Kullanıcının bayrak değişikliği: yerelde hemen uygulanır, sunucu için kuyruğa
/// eklenir. Aynı e-postanın bekleyen bayrak komutuyla birleştirilir; birleşim
/// başlangıç durumuna dönüyorsa komut iptal edilir.
pub(super) async fn set_flags(
    conn: &mut SqliteConnection,
    ids: &[MessageId],
    change: FlagChange,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    if change.is_empty() {
        return Err(DomainError::Validation("bayrak değişikliği boş".into()));
    }
    let mut changed = Vec::new();
    let mut events = Vec::new();
    let mut accounts = BTreeSet::new();
    let mut threads = BTreeSet::new();
    for &id in ids {
        let state = require_state(conn, id).await?;
        let next = state.flags.apply(&change);
        if next == state.flags {
            continue;
        }
        write_flags(conn, id, next, ctx).await?;
        let key = flags_coalesce_key(id);
        match queue::find_pending(conn, &key).await? {
            Some(pending) => {
                let previous: SetFlagsRollback = pending
                    .rollback
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(json_err("bayrak geri alma"))?
                    .ok_or_else(|| DomainError::Integrity("bayrak komutunda geri alma verisi yok".into()))?;
                let old: SetFlagsPayload = serde_json::from_value(pending.payload).map_err(json_err("bayrak yükü"))?;
                let merged = old.change.overlay(&change);
                if previous.previous.apply(&merged) == previous.previous {
                    queue::cancel(conn, pending.id, ctx).await?;
                } else {
                    let payload = serde_json::to_value(SetFlagsPayload { change: merged }).map_err(json_err("bayrak yükü"))?;
                    queue::update_payload(conn, pending.id, &payload, ctx).await?;
                }
            }
            None => {
                let command = NewCommand {
                    account_id: state.account_id,
                    op_kind: OpKind::SetFlags,
                    target_kind: TargetKind::Message,
                    target_id: id.as_uuid(),
                    payload: serde_json::to_value(SetFlagsPayload { change }).map_err(json_err("bayrak yükü"))?,
                    rollback: Some(
                        serde_json::to_value(SetFlagsRollback { previous: state.flags })
                            .map_err(json_err("bayrak geri alma"))?,
                    ),
                    idempotency_key: None,
                    coalesce_key: Some(key),
                    depends_on: None,
                    base_revision: Some(state.revision),
                };
                queue::insert_command(conn, &command, ctx).await?;
            }
        }
        accounts.insert(state.account_id);
        threads.insert(state.thread_id);
        events.push(SystemEvent::FolderChanged {
            folder_id: state.folder_id,
            inserted: Vec::new(),
            updated: vec![id],
            removed: Vec::new(),
        });
        changed.push(id);
    }
    for thread_id in threads {
        if thread::recompute(conn, thread_id).await? {
            events.push(SystemEvent::ThreadChanged { thread_id });
        }
    }
    events.extend(accounts.into_iter().map(|account_id| SystemEvent::OutboxChanged { account_id }));
    Ok(Applied::new(WriteOutcome::Messages(changed), events))
}

/// Kullanıcının taşıması: yerelde hemen uygulanır (UID hedefte bilinmez → NULL),
/// sunucu için kuyruğa eklenir. Ardışık taşımalar tek komutta birleşir; e-posta
/// başladığı klasöre geri dönerse komut iptal edilir ve UID geri yüklenir.
pub(super) async fn move_messages(
    conn: &mut SqliteConnection,
    ids: &[MessageId],
    target: FolderId,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let target_account = folder_account(conn, target).await?;
    let mut moved = Vec::new();
    let mut events = Vec::new();
    for &id in ids {
        let state = require_state(conn, id).await?;
        if state.account_id != target_account {
            return Err(DomainError::Validation("hesaplar arası taşıma bu işlemle yapılamaz".into()));
        }
        if state.folder_id == target {
            continue;
        }
        let key = move_coalesce_key(id);
        match queue::find_pending(conn, &key).await? {
            Some(pending) => {
                let old: MovePayload = serde_json::from_value(pending.payload).map_err(json_err("taşıma yükü"))?;
                if old.from_folder == target {
                    queue::cancel(conn, pending.id, ctx).await?;
                    write_location(conn, id, target, old.from_remote_uid, ctx).await?;
                } else {
                    let payload = serde_json::to_value(MovePayload { to_folder: target, ..old })
                        .map_err(json_err("taşıma yükü"))?;
                    queue::update_payload(conn, pending.id, &payload, ctx).await?;
                    write_location(conn, id, target, None, ctx).await?;
                }
            }
            None => {
                let command = NewCommand {
                    account_id: state.account_id,
                    op_kind: OpKind::Move,
                    target_kind: TargetKind::Message,
                    target_id: id.as_uuid(),
                    payload: serde_json::to_value(MovePayload {
                        from_folder: state.folder_id,
                        from_remote_uid: state.remote_uid,
                        to_folder: target,
                    })
                    .map_err(json_err("taşıma yükü"))?,
                    rollback: Some(
                        serde_json::to_value(MoveRollback {
                            folder_id: state.folder_id,
                            remote_uid: state.remote_uid,
                        })
                        .map_err(json_err("taşıma geri alma"))?,
                    ),
                    idempotency_key: None,
                    coalesce_key: Some(key),
                    depends_on: None,
                    base_revision: Some(state.revision),
                };
                queue::insert_command(conn, &command, ctx).await?;
                write_location(conn, id, target, None, ctx).await?;
            }
        }
        events.push(SystemEvent::FolderChanged {
            folder_id: state.folder_id,
            inserted: Vec::new(),
            updated: Vec::new(),
            removed: vec![id],
        });
        events.push(SystemEvent::FolderChanged {
            folder_id: target,
            inserted: vec![id],
            updated: Vec::new(),
            removed: Vec::new(),
        });
        moved.push(id);
    }
    if !moved.is_empty() {
        events.push(SystemEvent::OutboxChanged {
            account_id: target_account,
        });
    }
    Ok(Applied::new(WriteOutcome::Messages(moved), events))
}

/// Önizlemeyi ve gövde blob'larını değiştirir (yeniden ayrıştırma onarımı).
pub(super) async fn repair_body(
    conn: &mut SqliteConnection,
    id: MessageId,
    snippet: &str,
    body_text_blob: Option<rustlook_core::model::BlobHash>,
    body_html_blob: Option<rustlook_core::model::BlobHash>,
    ctx: &OpContext,
) -> DomainResult<Applied> {
    let folder: Option<uuid::Uuid> = sqlx::query_scalar(
        "UPDATE messages SET snippet = ?1, \
           body_text_blob_hash = COALESCE(?2, body_text_blob_hash), \
           body_html_blob_hash = COALESCE(?3, body_html_blob_hash), \
           revision = revision + 1, updated_at = ?4 \
         WHERE id = ?5 RETURNING folder_id",
    )
    .bind(snippet)
    .bind(body_text_blob.map(|h| h.as_bytes().to_vec()))
    .bind(body_html_blob.map(|h| h.as_bytes().to_vec()))
    .bind(ctx.now)
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
    .await
    .map_err(db_err("ileti gövdesi onarımı"))?;
    let events = folder
        .map(|folder| {
            vec![SystemEvent::FolderChanged {
                folder_id: FolderId::from_uuid(folder),
                inserted: Vec::new(),
                updated: vec![id],
                removed: Vec::new(),
            }]
        })
        .unwrap_or_default();
    Ok(Applied::new(WriteOutcome::Done, events))
}
